//! Vanilla `SkyParameters(CelestialCoordinate, CelestialDatabase)` and the
//! `CelestialGraphics` it uses (drawWorld, worldHorizonImages): the sky of a
//! celestial World (or of a ship orbiting it) shows the parent planet, the
//! other satellites and the planet horizon, built from the
//! CelestialDatabase entries exactly like Vanilla so image paths and
//! positions agree with what a Vanilla server sends.

use super::celestial_master::{CelestialCoord, CelestialMasterDatabase, CelestialParameters};
use super::random::{self, RandomSource, StaticPart};
use crate::root::RustRoot;
use anyhow::Result;
use serde_json::{json, Value as JsonValue};

/// `%g` with precision 6, as Star's
/// `strf("%s", float)` prints it.
pub fn cpp_float(value: f64) -> String {
    if value == 0.0 { return if value.is_sign_negative() { "-0".into() } else { "0".into() }; }
    if !value.is_finite() { return if value.is_nan() { "nan".into() } else if value > 0.0 { "inf".into() } else { "-inf".into() }; }
    let exponent = value.abs().log10().floor() as i32;
    // Round to 6 significant digits first; rounding can bump the exponent.
    let scientific = format!("{:.5e}", value);
    let (mantissa, exp) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exp: i32 = exp.parse().unwrap_or(exponent);
    if !(-4..6).contains(&exp) {
        let mantissa = trim_zeros(mantissa);
        let sign = if exp < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exp.abs());
    }
    let decimals = (5 - exp).max(0) as usize;
    trim_zeros(&format!("{:.*}", decimals, value)).to_owned()
}

fn trim_zeros(s: &str) -> &str {
    if !s.contains('.') { return s; }
    s.trim_end_matches('0').trim_end_matches('.')
}

fn parameter<'a>(p: &'a CelestialParameters, key: &str) -> &'a JsonValue {
    p.parameters.get(key).unwrap_or(&JsonValue::Null)
}

fn image_scale(p: &CelestialParameters) -> f64 {
    parameter(p, "imageScale").as_f64().unwrap_or(1.0)
}

/// `CelestialParameters::randomizeParameterRange(range, mix, name)`.
fn randomize_range(p: &CelestialParameters, range: &JsonValue, mix: i32, name: &str) -> JsonValue {
    let Some(range) = range.as_array().filter(|r| r.len() == 2) else { return JsonValue::Null; };
    let parts = [StaticPart::I32(mix), StaticPart::U64(p.seed), StaticPart::Str(name)];
    if range[0].is_i64() || range[0].is_u64() {
        let (min, max) = (range[0].as_i64().unwrap_or(0), range[1].as_i64().unwrap_or(0));
        let width = (max - min + 1) as u64;
        json!((random::static_u64(&parts) % width) as i64 + min)
    } else {
        let (min, max) = (range[0].as_f64().unwrap_or(0.0), range[1].as_f64().unwrap_or(0.0));
        json!(random::static_f64(&parts) * (max - min) + min)
    }
}

/// `randomizeParameterRange(name, mix)`.
fn randomize_named(p: &CelestialParameters, name: &str, mix: i32) -> JsonValue {
    randomize_range(p, parameter(p, name), mix, name)
}

fn int_text(v: &JsonValue) -> String { v.as_i64().map_or_else(|| cpp_float(v.as_f64().unwrap_or(0.0)), |i| i.to_string()) }

fn liquid_name(root: &RustRoot, id: u64) -> String {
    root.gameplay().liquid(id as u8).map(|l| l.name.to_string()).unwrap_or_default()
}

fn merged_graphics(root: &RustRoot, key: &str, type_name: &str) -> Result<JsonValue> {
    let config = root.assets().read_json(&format!("/celestial.config:{key}"))?;
    let mut merged = config.get("default").cloned().unwrap_or_else(|| json!({}));
    if let Some(over) = config.get(type_name) { merged = crate::item::json_merge(merged, over.clone()); }
    Ok(merged)
}

fn gfx_str<'a>(g: &'a JsonValue, k: &str) -> &'a str { g.get(k).and_then(JsonValue::as_str).unwrap_or("") }

/// `CelestialGraphics::drawWorld(parameters, overrideShadowParameters)`.
pub fn draw_world(root: &RustRoot, p: &CelestialParameters, shadow: Option<&CelestialParameters>) -> Result<Vec<(String, f64)>> {
    let shadow = shadow.unwrap_or(p);
    let kind = parameter(p, "worldType").as_str().unwrap_or("");
    let mut layers = Vec::new();
    let scale = image_scale(p);
    match kind {
        "Terrestrial" => {
            let Some(v) = p.visitable.as_ref().filter(|v| v["type"] == "TerrestrialWorldParameters") else { return Ok(layers); };
            let g = merged_graphics(root, "terrestrialGraphics", v["typeName"].as_str().unwrap_or(""))?;
            let (liquid_images, base_images, shadow_images, dynamics_images) =
                (gfx_str(&g, "liquidImages"), gfx_str(&g, "baseImages"), gfx_str(&g, "shadowImages"), gfx_str(&g, "dynamicsImages"));
            let base_count = g.get("baseCount").and_then(JsonValue::as_i64).unwrap_or(0);
            let liquid = v["surfaceLiquid"].as_u64().unwrap_or(0);
            let hue = v["hueShift"].as_f64().unwrap_or(0.0) as f32 as f64;
            let biome = v["primaryBiome"].as_str().unwrap_or("");
            if liquid != 0 && !liquid_images.is_empty() {
                layers.push((liquid_images.replace("<liquid>", &liquid_name(root, liquid)), scale));
            } else if base_count > 0 {
                layers.push((format!("{}?hueshift={}", base_images.replace("<biome>", biome).replace("<num>", &base_count.to_string()), cpp_float(hue)), scale));
            }
            for i in 0..base_count {
                let base = base_images.replace("<num>", &(base_count - i).to_string());
                let dynamic = if dynamics_images.is_empty() { String::new() } else {
                    format!("?addmask={}", dynamics_images.replace("<num>", &int_text(&randomize_range(p, g.get("dynamicsRange").unwrap_or(&JsonValue::Null), i as i32, ""))))
                };
                let hue_text = if hue != 0.0 { format!("?hueshift={}", cpp_float(hue)) } else { String::new() };
                layers.push((format!("{base}{hue_text}{dynamic}"), scale));
            }
            if !shadow_images.is_empty() {
                let n = randomize_range(shadow, g.get("shadowNumber").unwrap_or(&JsonValue::Null), 0, "");
                layers.push((shadow_images.replace("<num>", &int_text(&n)), scale));
            }
        }
        "Asteroids" => {
            let masks = parameter(p, "masks").as_i64().unwrap_or(0);
            let (mask_images, dynamics) = (parameter(p, "maskImages").as_str().unwrap_or(""), parameter(p, "dynamicsImages").as_str().unwrap_or(""));
            for i in 0..masks {
                let mask = mask_images.replace("<num>", &(masks - i).to_string());
                let dynamic = dynamics.replace("<num>", &int_text(&randomize_named(p, "dynamicsRange", i as i32)));
                layers.push((format!("{mask}?addmask={dynamic}"), scale));
            }
        }
        "FloatingDungeon" => {
            layers.push((parameter(p, "image").as_str().unwrap_or("").to_owned(), scale));
            let dynamics = parameter(p, "dynamicsImages").as_str().unwrap_or("");
            if !dynamics.is_empty() {
                layers.push((dynamics.replace("<num>", &int_text(&randomize_named(p, "dynamicsRange", 0))), scale));
            }
        }
        "GasGiant" => {
            let g = root.assets().read_json("/celestial.config:gasGiantGraphics")?;
            let (base, shadow_images, dynamics, overlay) = (gfx_str(&g, "baseImage"), gfx_str(&g, "shadowImages"), gfx_str(&g, "dynamicsImages"), gfx_str(&g, "overlayImages"));
            let overlay_count = g.get("overlayCount").and_then(JsonValue::as_i64).unwrap_or(0);
            let range = |k: &str| g.get(k).cloned().unwrap_or(JsonValue::Null);
            // randomizeParameterRange returns a Json double; toFloat narrows.
            let mut hue = randomize_range(p, &range("primaryHueShiftRange"), 0, "").as_f64().unwrap_or(0.0) as f32;
            if !base.is_empty() { layers.push((format!("{base}?hueshift={}", cpp_float(hue as f64)), scale)); }
            if !overlay.is_empty() {
                for i in 0..overlay_count {
                    hue += randomize_range(p, &range("hueShiftOffsetRange"), 0, "").as_f64().unwrap_or(0.0) as f32;
                    let mask = dynamics.replace("<num>", &int_text(&randomize_range(p, &range("dynamicsRange"), i as i32, "")));
                    let image = overlay.replace("<num>", &i.to_string());
                    layers.push((format!("{image}?hueshift={}?addmask={mask}", cpp_float(hue as f64)), scale));
                }
            }
            if !shadow_images.is_empty() {
                let n = randomize_range(shadow, &range("shadowNumber"), 0, "");
                layers.push((shadow_images.replace("<num>", &int_text(&n)), scale));
            }
        }
        _ => {}
    }
    Ok(layers)
}

/// `CelestialGraphics::worldHorizonImages`.
pub fn world_horizon_images(root: &RustRoot, p: &CelestialParameters) -> Result<Vec<(String, String)>> {
    let lr = |base: &str| (base.replace("<selector>", "l"), base.replace("<selector>", "r"));
    let mut out = Vec::new();
    match parameter(p, "worldType").as_str().unwrap_or("") {
        "Terrestrial" => {
            let Some(v) = p.visitable.as_ref().filter(|v| v["type"] == "TerrestrialWorldParameters") else { return Ok(out); };
            let g = merged_graphics(root, "terrestrialHorizonGraphics", v["typeName"].as_str().unwrap_or(""))?;
            let (base, atmo, shadow, mask, liquid_textures) = (gfx_str(&g, "baseImages"), gfx_str(&g, "atmosphereTextures"),
                gfx_str(&g, "shadowTextures"), gfx_str(&g, "maskTextures"), gfx_str(&g, "liquidTextures"));
            let pair = |k: &str| g.get(k).and_then(JsonValue::as_array).map_or([0, 0], |a| [a[0].as_i64().unwrap_or(0), a.get(1).and_then(JsonValue::as_i64).unwrap_or(0)]);
            let (mask_range, per_planet) = (pair("maskRange"), pair("maskPerPlanetRange"));
            // HueShiftImageOperation::hueShiftDegrees(h) stores h / 360 and
            // prints amount * 360 (both in f32).
            let hue = (v["hueShift"].as_f64().unwrap_or(0.0) as f32 / 360.0) * 360.0;
            let biome_hue = format!("?hueshift={}", cpp_float(hue as f64));
            let liquid = v["surfaceLiquid"].as_u64().unwrap_or(0);
            if liquid != 0 {
                let mut rng = RandomSource::new(p.seed);
                let count = rng.i64_range(per_planet[0], per_planet[1]);
                let masks: Vec<i64> = (0..count).map(|_| rng.i64_range(mask_range[0], mask_range[1])).collect();
                out.push(lr(&liquid_textures.replace("<liquid>", &liquid_name(root, liquid))));
                let (mut left, mut right) = (Vec::new(), Vec::new());
                for m in masks {
                    let (l, r) = lr(&mask.replace("<mask>", &m.to_string()));
                    left.push(l);
                    right.push(r);
                }
                let op = |list: &[String]| if list.is_empty() { String::new() } else { format!("?addmask={};0;0", list.join("+")) };
                let (l, r) = lr(&format!("{base}{biome_hue}"));
                out.push((l + &op(&left), r + &op(&right)));
            } else {
                out.push(lr(&format!("{base}{biome_hue}")));
            }
            if parameter(p, "atmosphere").as_bool().unwrap_or(true) { out.push(lr(atmo)); }
            out.push(lr(shadow));
        }
        "Asteroids" => {
            let horizon = root.assets().read_json("/celestial.config:asteroidsHorizons")?;
            out.push(lr(horizon.as_str().unwrap_or("")));
        }
        "FloatingDungeon" => {
            let horizons = root.assets().read_json("/celestial.config:floatingDungeonHorizons")?;
            let dungeon = p.visitable.as_ref().and_then(|v| v["primaryDungeon"].as_str()).unwrap_or("");
            if let Some(h) = horizons.get(dungeon).and_then(JsonValue::as_str) { out.push(lr(h)); }
        }
        _ => {}
    }
    Ok(out)
}

fn layer_json(layers: &[(String, f64)], pos: [f32; 2]) -> JsonValue {
    json!({"layers": layers.iter().map(|(image, scale)| json!({"image": image, "scale": scale})).collect::<Vec<_>>(), "pos": pos})
}

fn sky_position(own: u64, other: u64) -> [f32; 2] {
    [random::static_f32(&[StaticPart::U64(own), StaticPart::U64(other), StaticPart::Str("x")]),
     random::static_f32(&[StaticPart::U64(own), StaticPart::U64(other), StaticPart::Str("y")])]
}

/// `SkyParameters()` defaults (`toJson`). Vanilla's default leaves
/// `horizonClouds` uninitialised; false matches every Barren sky.
pub fn empty_sky() -> JsonValue {
    json!({"seed": 0, "dayLength": null, "planet": null, "satellites": [], "horizonImages": [], "horizonClouds": false,
        "skyType": "barren", "skyColoring": null, "ambientLightLevel": [0, 0, 0], "spaceLevel": null, "surfaceLevel": null})
}

/// `SkyParameters(Json const& config)` followed by `toJson()`: the form an
/// instance World's `/instance_worlds.config` `skyParameters` is stored in.
/// A null config gives the default (Barren, black) sky.
pub fn sky_parameters_from_config(config: &JsonValue) -> Result<JsonValue> {
    use crate::assets::star_json::star_uint_cast;
    let mut sky = empty_sky();
    if config.is_null() { return Ok(sky); }
    let seed = star_uint_cast(config.get("seed").unwrap_or(&JsonValue::Null))
        .map_err(|error| anyhow::anyhow!("skyParameters.seed: {error}"))?;
    sky["seed"] = json!(seed);
    sky["dayLength"] = config.get("dayLength").cloned().unwrap_or(JsonValue::Null);
    let layer = |v: &JsonValue| -> Result<JsonValue> {
        let pos = if let Some(pos) = v.get("pos") { pos.clone() } else if let Some(other) = v.get("seed") {
            json!(sky_position(seed, star_uint_cast(other)?))
        } else { json!([0.0, 0.0]) };
        let layers = v.get("layers").and_then(JsonValue::as_array).map(|layers| layers.iter()
            .map(|l| json!({"image": l.get("image").cloned().unwrap_or(JsonValue::Null), "scale": l.get("scale").cloned().unwrap_or(JsonValue::Null)}))
            .collect::<Vec<_>>()).unwrap_or_default();
        Ok(json!({"layers": layers, "pos": pos}))
    };
    if let Some(planet) = config.get("planet").filter(|planet| !planet.is_null()) { sky["planet"] = layer(planet)?; }
    if let Some(satellites) = config.get("satellites").and_then(JsonValue::as_array) {
        sky["satellites"] = JsonValue::Array(satellites.iter().map(layer).collect::<Result<_>>()?);
    }
    if let Some(images) = config.get("horizonImages").and_then(JsonValue::as_array) {
        sky["horizonImages"] = JsonValue::Array(images.iter().map(|v| json!({"left": v.get("left").cloned().unwrap_or(JsonValue::Null), "right": v.get("right").cloned().unwrap_or(JsonValue::Null)})).collect());
    }
    sky["horizonClouds"] = json!(config.get("horizonClouds").and_then(JsonValue::as_bool).unwrap_or(true));
    let sky_type = config.get("skyType").and_then(JsonValue::as_str).unwrap_or("barren").to_ascii_lowercase();
    if !matches!(sky_type.as_str(), "barren" | "atmospheric" | "atmosphereless" | "orbital" | "warp" | "space") {
        anyhow::bail!("skyParameters.skyType: unknown SkyType '{sky_type}'");
    }
    sky["skyType"] = json!(sky_type);
    if let Some(colors) = config.get("skyColoring") {
        sky["skyColoring"] = colors.clone();
        sky["ambientLightLevel"] = JsonValue::Null;
    } else if let Some(ambient) = config.get("ambientLightLevel") {
        sky["ambientLightLevel"] = ambient.clone();
    }
    sky["spaceLevel"] = config.get("spaceLevel").cloned().unwrap_or(JsonValue::Null);
    sky["surfaceLevel"] = config.get("surfaceLevel").cloned().unwrap_or(JsonValue::Null);
    Ok(sky)
}

/// `SkyParameters::readVisitableParameters` into the JSON form.
fn read_visitable(sky: &mut JsonValue, visitable: Option<&JsonValue>) {
    match visitable {
        Some(v) if v["type"] == "TerrestrialWorldParameters" => {
            sky["dayLength"] = v["dayLength"].clone();
            let airless = v["airless"].as_bool().unwrap_or(false);
            sky["skyType"] = json!(if airless { "atmosphereless" } else { "atmospheric" });
            sky["horizonClouds"] = json!(!airless);
            sky["skyColoring"] = v["skyColoring"].clone();
            sky["ambientLightLevel"] = JsonValue::Null;
            sky["spaceLevel"] = v["spaceLayer"]["layerMinHeight"].clone();
            sky["surfaceLevel"] = v["atmosphereLayer"]["layerMinHeight"].clone();
        }
        other => {
            sky["skyType"] = json!("barren");
            sky["horizonClouds"] = json!(false);
            sky["skyColoring"] = JsonValue::Null;
            sky["ambientLightLevel"] = other.and_then(|v| v.get("ambientLightLevel")).cloned().unwrap_or(json!([0, 0, 0]));
        }
    }
}

/// `SkyParameters(coordinate, celestialDatabase)` as its `toJson()` form
/// (`UniverseServer::celestialSkyParameters`: the default for invalid
/// coordinates and systems).
pub fn celestial_sky_parameters(root: &RustRoot, database: &CelestialMasterDatabase, coordinate: CelestialCoord) -> Result<JsonValue> {
    let mut sky = empty_sky();
    if coordinate.is_null() || coordinate.planet == 0 || !database.coordinate_valid(coordinate)? { return Ok(sky); }
    let Some(params) = database.parameters(coordinate)? else { return Ok(sky); };
    sky["seed"] = json!(random::static_u64(&[StaticPart::U64(params.seed), StaticPart::Str("SkySeed")]));
    let planet_coordinate = CelestialCoord { satellite: 0, ..coordinate };
    if coordinate.satellite != 0 {
        if let Some(planet) = database.parameters(planet_coordinate)? {
            sky["planet"] = layer_json(&draw_world(root, &planet, None)?, sky_position(params.seed, planet.seed));
        }
    }
    let parent = database.parameters(planet_coordinate)?;
    let mut moons = Vec::new();
    for satellite in database.children(planet_coordinate)? {
        if satellite == coordinate { continue; }
        if let Some(moon) = database.parameters(satellite)? {
            moons.push(layer_json(&draw_world(root, &moon, parent.as_ref())?, sky_position(params.seed, moon.seed)));
        }
    }
    sky["satellites"] = json!(moons);
    sky["horizonImages"] = json!(world_horizon_images(root, &params)?.into_iter()
        .map(|(left, right)| json!({"left": left, "right": right})).collect::<Vec<_>>());
    read_visitable(&mut sky, params.visitable.as_ref());
    Ok(sky)
}

#[cfg(test)]
mod vanilla_reference_tests {
    use super::*;
    use crate::assets::{AssetDatabase, AssetDatabaseOptions};
    use std::sync::Arc;

    /// Numbers compare at f32 precision (Vanilla stores them as floats).
    fn same(a: &JsonValue, b: &JsonValue, path: &str) {
        match (a, b) {
            (JsonValue::Number(x), JsonValue::Number(y)) => assert_eq!(x.as_f64().unwrap() as f32, y.as_f64().unwrap() as f32, "{path}"),
            (JsonValue::Array(x), JsonValue::Array(y)) => {
                assert_eq!(x.len(), y.len(), "{path} length");
                for (i, (x, y)) in x.iter().zip(y).enumerate() { same(x, y, &format!("{path}[{i}]")); }
            }
            (JsonValue::Object(x), JsonValue::Object(y)) => {
                let keys: std::collections::BTreeSet<_> = x.keys().chain(y.keys()).collect();
                for k in keys { same(x.get(k).unwrap_or(&JsonValue::Null), y.get(k).unwrap_or(&JsonValue::Null), &format!("{path}.{k}")); }
            }
            _ => assert_eq!(a, b, "{path}"),
        }
    }

    /// The skyParameters Vanilla stored in two real server saves (a moon of
    /// a gas giant, and a planet with one moon) are reproduced exactly.
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn vanilla_saved_sky_parameters_match() {
        let assets_path = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
        let root = Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        let database = CelestialMasterDatabase::new(root.clone()).unwrap();
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vanilla_sky");
        for (file, coordinate) in [
            ("355568916_866549631_-214591925_6_2.json", "355568916:866549631:-214591925:6:2"),
            ("370321524_-427688776_-216844235_10.json", "370321524:-427688776:-216844235:10"),
        ] {
            let expected: JsonValue = serde_json::from_slice(&std::fs::read(fixtures.join(file)).unwrap()).unwrap();
            let sky = celestial_sky_parameters(&root, &database, CelestialCoord::parse(coordinate).unwrap()).unwrap();
            same(&sky, &expected, coordinate);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::cpp_float;
    #[test]
    fn floats_print_like_cpp_streams() {
        assert_eq!(cpp_float(-5.0), "-5");
        assert_eq!(cpp_float(12.5), "12.5");
        assert_eq!(cpp_float(0.1 + 0.2), "0.3");
        assert_eq!(cpp_float(123456.7), "123457");
        assert_eq!(cpp_float(1234567.0), "1.23457e+06");
        assert_eq!(cpp_float(0.0001), "0.0001");
        assert_eq!(cpp_float(0.00001), "1e-05");
        assert_eq!(cpp_float(-4.999999523162842), "-5");
    }
}
