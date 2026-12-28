//! Celestial worlds (Vanilla `UniverseServer::celestialWorldPromise` +
//! `WorldTemplate(CelestialCoordinate, CelestialDatabase)`): a
//! `CelestialWorld:x:y:z:planet[:satellite]` is generated on first use from
//! the body's CelestialParameters (seed, terrestrial type, size), so the
//! World matches what the navigation map shows for it.

use super::service::W2Services;
use crate::worldgen::celestial_master::{CelestialCoord, CelestialMasterDatabase, CelestialParameters};
use anyhow::{bail, Context, Result};
use serde_json::Value as JsonValue;

/// The terrestrial generation profile of a celestial body (seed, type from
/// `randomizeParameterList("terrestrialType")`, size, coordinate).
pub fn terrestrial_profile(database: &CelestialMasterDatabase, key: &str, parameters: &CelestialParameters) -> Result<crate::worldgen::PlanetBootstrapProfile> {
    let coordinate = parameters.coordinate;
    let kind = parameters.randomize_parameter_list("terrestrialType", 0)
        .and_then(|v| v.as_str().map(str::to_owned)).context("terrestrial body without terrestrialType")?;
    let size = parameters.parameters.get("worldSize").and_then(JsonValue::as_str).context("terrestrial body without worldSize")?;
    let system_name = database.parameters(CelestialCoord::system(coordinate.location))?.map(|p| p.name).unwrap_or_default();
    Ok(crate::worldgen::PlanetBootstrapProfile {
        format_version: 1,
        display_name: parameters.name.clone(),
        world_id: key.to_owned(),
        coordinate: [coordinate.location[0], coordinate.location[1], coordinate.location[2], coordinate.planet],
        system_name: if system_name.is_empty() { parameters.name.clone() } else { system_name },
        terrestrial_type: kind,
        planet_size: size.to_owned(),
        seed: parameters.seed,
        export_manifest: String::new(),
    })
}

impl W2Services {
    /// The universe storage directory (Vanilla `m_storageDirectory`).
    pub fn universe_directory(&self) -> std::path::PathBuf { self.instances().directory().to_path_buf() }

    /// Store a ship World's SkyParameters (`stopFlyingSkyAt` destination)
    /// so its next WorldStart shows them.
    pub fn store_ship_sky(&self, world: &str, sky: JsonValue) -> Result<()> {
        let key = super::canonical_world_key(world)?;
        if let Some(mut manifest) = self.repository().load_generation_manifest(&key)? {
            if manifest.sky_parameters != sky {
                manifest.sky_parameters = sky;
                self.repository().save_generation_manifest(&key, &manifest)?;
            }
        }
        Ok(())
    }

    /// `WorldServer::setOrbitalSky(celestialSkyParameters(shipCoordinate))`
    /// for a ship World: stored with the World and sent with its next
    /// WorldStart (the Sky type stays Orbital).
    pub fn set_orbital_sky(&self, world: &str, coordinate: CelestialCoord) -> Result<()> {
        let key = super::canonical_world_key(world)?;
        if !self.repository().exists(&key) { return Ok(()); }
        let root = self.root().clone();
        let database = CelestialMasterDatabase::shared(&root)?;
        let sky = crate::worldgen::celestial_sky::celestial_sky_parameters(&root, &database, coordinate)?;
        let save = |repository: &super::repository::RustWorldRepository| -> Result<()> {
            if let Some(mut manifest) = repository.load_generation_manifest(&key)? {
                if manifest.sky_parameters != sky {
                    manifest.sky_parameters = sky.clone();
                    repository.save_generation_manifest(&key, &manifest)?;
                }
            }
            Ok(())
        };
        save(self.repository())
    }

    /// Create the celestial World `key` when it is not stored yet. Returns
    /// false when the coordinate is not a visitable body.
    pub(super) fn ensure_celestial_world(&self, key: &str) -> Result<bool> {
        if self.repository().exists(key) { return Ok(true); }
        let coordinate = CelestialCoord::parse(key.strip_prefix("CelestialWorld:").context("celestial world key")?)?;
        if coordinate.planet == 0 { return Ok(false); }
        let root = self.root().clone();
        let database = CelestialMasterDatabase::shared(&root)?;
        let (mut stored, parameters) = match self.vanilla_planet(coordinate) {
            Some((world, parameters)) => (Some(world), Some(parameters)),
            None => (None, database.parameters(coordinate)?),
        };
        let Some(parameters) = parameters else { return Ok(false); };
        let Some(visitable) = parameters.visitable.clone() else { return Ok(false); };
        // celestialWorldPromise: one WorkerPool promise per World, so only this
        // World's creation is serialised.
        let lock = self.instances().creation_lock(key)?;
        let _creating = lock.lock().map_err(|_| anyhow::anyhow!("world creation lock poisoned"))?;
        if self.repository().exists(key) { return Ok(true); }
        tracing::info!(world = %key, name = %parameters.name, "UniverseServer: Creating celestial world");
        let transaction = self.repository().begin_create_transaction(key)?;
        let mut generated = match visitable.get("type").and_then(JsonValue::as_str).unwrap_or_default() {
            "TerrestrialWorldParameters" => {
                let profile = terrestrial_profile(&database, key, &parameters)?;
                match &stored {
                    Some(_) => crate::worldgen::generate_stored_planet(profile, &visitable, &root, self.engine_config(), |s| transaction.save_sector(s))?,
                    None => crate::worldgen::generate_bootstrap_planet(profile, &root, self.engine_config(), |s| transaction.save_sector(s))?,
                }
            }
            "FloatingDungeonWorldParameters" => {
                let dungeon_world = parameters.parameters.get("dungeonWorld").and_then(JsonValue::as_str).context("floating dungeon body without dungeonWorld")?;
                let overrides = crate::worldgen::InstanceWorldOverrides {
                    level: None, beam_up_rule: None, disable_death_drops: false, sky_parameters: JsonValue::Null,
                };
                crate::worldgen::generate_floating_dungeon_world(&root, key, dungeon_world, parameters.seed, &overrides, &[],
                    |s| transaction.save_sector(s))?
            }
            "AsteroidsWorldParameters" => {
                let c = [coordinate.location[0], coordinate.location[1], coordinate.location[2], coordinate.planet];
                crate::worldgen::generate_asteroids_world(&root, key, c, &parameters.name, parameters.seed, &visitable,
                    self.engine_config(), |s| transaction.save_sector(s))?
            }
            other => bail!("celestial world {key}: {other} worlds are not generated yet"),
        };
        // WorldTemplate: celestialParameters and worldParameters are the
        // CelestialDatabase entry's.
        generated.manifest.celestial_parameters = parameters.disk_store();
        generated.manifest.client_world_parameters = visitable;
        generated.manifest.sky_parameters = crate::worldgen::celestial_sky::celestial_sky_parameters(&root, &database, coordinate)?;
        if let Some(world) = stored.as_mut() { self.overlay_vanilla_planet(world, &transaction, &mut generated)?; }
        transaction.save_generation_manifest(&generated.manifest)?;
        transaction.commit(&generated.metadata)?;
        if let Some(world) = stored { self.restore_vanilla_entities(key, &world, false)?; }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{AssetDatabase, AssetDatabaseOptions};
    use std::sync::Arc;

    /// nextStarterWorld finds a garden/small body whose system also has a
    /// forest and a desert world; its generated World carries exactly the
    /// map's TerrestrialWorldParameters (WorldTemplate uses the database's).
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn starter_world_is_found_and_generates_like_its_map_entry() {
        let assets_path = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
        let root = Arc::new(crate::root::RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        let database = CelestialMasterDatabase::new(root.clone()).unwrap();
        let started = std::time::Instant::now();
        let starter = database.find_starter_world(Some(1234)).unwrap().expect("starter world found");
        eprintln!("starter {starter} in {:?}", started.elapsed());
        let parameters = database.parameters(starter).unwrap().unwrap();
        let visitable = parameters.visitable.clone().unwrap();
        assert_eq!(visitable["primaryBiome"], "garden");
        assert_eq!(visitable["sizeName"], "small");
        let mut biomes = Vec::new();
        for planet in database.children(CelestialCoord::system(starter.location)).unwrap() {
            for body in std::iter::once(planet).chain(database.children(planet).unwrap()) {
                if let Some(v) = database.parameters(body).unwrap().and_then(|p| p.visitable) { biomes.push(v["primaryBiome"].as_str().unwrap_or("").to_owned()); }
            }
        }
        assert!(biomes.iter().any(|b| b == "forest") && biomes.iter().any(|b| b == "desert"), "required system worlds: {biomes:?}");

        let key = format!("CelestialWorld:{starter}");
        let profile = terrestrial_profile(&database, &key, &parameters).unwrap();
        let generated = crate::worldgen::generate_bootstrap_planet(profile, &root, &crate::config::EngineConfig::default(), |_| Ok(())).unwrap();
        assert_eq!(generated.manifest.client_world_parameters, visitable, "World parameters equal the map entry");
        assert_eq!(generated.metadata.world_key, key);
    }

    /// Speed and output of whole-planet generation. The hashes cover every
    /// stage's tiles, liquids and the full manifest, and must not change with
    /// optimisations.
    #[test]
    #[ignore = "benchmark; requires FLUX_TEST_ASSETS"]
    fn planet_generation_benchmark() {
        let _ = tracing_subscriber::fmt().with_writer(std::io::stderr).with_env_filter("unbound_flux::worldgen::planet=info").with_ansi(false).try_init();
        let assets_path = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
        let root = Arc::new(crate::root::RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        let database = CelestialMasterDatabase::new(root.clone()).unwrap();
        let wanted = std::env::var("FLUX_BENCH_PLANETS").unwrap_or_else(|_| "garden,barren,ocean,tundra,desert,magma".to_owned());
        let systems = database.scan_systems([370321400, -427689000], [370321900, -427688500]).unwrap();
        for kind in wanted.split(',') {
            let parameters = systems.iter().flat_map(|system| database.children(*system).unwrap())
                .filter_map(|planet| database.parameters(planet).unwrap())
                .find(|p| p.visitable.as_ref().is_some_and(|v| v["typeName"] == kind));
            let parameters = parameters.unwrap_or_else(|| panic!("no {kind} planet nearby"));
            let key = format!("CelestialWorld:{}", parameters.coordinate);
            let profile = terrestrial_profile(&database, &key, &parameters).unwrap();
            let started = std::time::Instant::now();
            let sectors = std::sync::atomic::AtomicUsize::new(0);
            let generated = crate::worldgen::generate_bootstrap_planet(profile, &root, &crate::config::EngineConfig::default(), |_| { sectors.fetch_add(1, std::sync::atomic::Ordering::Relaxed); Ok(()) }).unwrap();
            let elapsed = started.elapsed();
            use sha2::Digest;
            let manifest = serde_json::to_vec(&generated.manifest).unwrap();
            if let Some(dir) = std::env::var_os("FLUX_BENCH_DUMP") { std::fs::write(std::path::Path::new(&dir).join(format!("{kind}-{}.json", crate::runtime::process_id())), &manifest).unwrap(); }
            eprintln!("BENCH {kind} {key} in {elapsed:?}");
            eprintln!("HASH {kind} sectors={sectors:?} {:?} manifest={:x}", generated.manifest.stage_hashes, sha2::Sha256::digest(&manifest));
        }
    }

    /// An asteroid field from the map generates like buildAsteroidsLayout:
    /// rock inside [asteroidBottomLevel, asteroidTopLevel), empty space
    /// outside, the spawn inside the belt, the body's parameters kept.
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn asteroid_field_generates_inside_its_belt() {
        let assets_path = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
        let root = Arc::new(crate::root::RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        let database = CelestialMasterDatabase::new(root.clone()).unwrap();
        let mut found = None;
        'search: for system in database.scan_systems([370321000, -427689000], [370322000, -427688000]).unwrap() {
            for planet in database.children(system).unwrap() {
                let p = database.parameters(planet).unwrap().unwrap();
                if p.visitable.as_ref().is_some_and(|v| v["type"] == "AsteroidsWorldParameters") { found = Some(p); break 'search; }
            }
        }
        let parameters = found.expect("an asteroid field near the reference system");
        let visitable = parameters.visitable.clone().unwrap();
        let c = parameters.coordinate;
        let key = format!("CelestialWorld:{c}");
        let solid_in = std::sync::atomic::AtomicUsize::new(0);
        let solid_out = std::sync::atomic::AtomicUsize::new(0);
        let (bottom, top) = (visitable["asteroidBottomLevel"].as_i64().unwrap() as i32, visitable["asteroidTopLevel"].as_i64().unwrap() as i32);
        let generated = crate::worldgen::generate_asteroids_world(&root, &key, [c.location[0], c.location[1], c.location[2], c.planet],
            &parameters.name, parameters.seed, &visitable, &crate::config::EngineConfig::default(), |sector| {
                for (i, tile) in sector.tiles.iter().enumerate() {
                    let y = sector.position.y * crate::game::WORLD_SECTOR_SIZE + (i as i32 / crate::game::WORLD_SECTOR_SIZE);
                    if tile.foreground_material != crate::root::EMPTY_MATERIAL_ID {
                        if (bottom - 200..top + 200).contains(&y) { &solid_in } else { &solid_out }.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                Ok(())
            }).unwrap();
        let (solid_in, solid_out) = (solid_in.into_inner(), solid_out.into_inner());
        eprintln!("{key} {}: solid in belt {solid_in}, outside {solid_out}, spawn {:?}", parameters.name, generated.metadata.spawn);
        assert!(solid_in > 100_000, "asteroids generated");
        assert_eq!(solid_out, 0, "nothing outside the belt");
        let spawn = generated.metadata.spawn;
        assert!((bottom as f32..top as f32).contains(&spawn.y), "spawn inside the belt");
        assert_eq!(generated.manifest.client_world_parameters, visitable);
    }
}
