//! Instance worlds (Vanilla `UniverseServer::instanceWorldPromise`,
//! `instanceWorldStoredOrActive`, temp world index and expiry,
//! `shutdownInactiveWorlds`).
//!
//! `/instance_worlds.config` decides the world type (FloatingDungeon,
//! Terrestrial; Asteroids comes with the space stage), persistence
//! (`persistent` worlds live forever, others are temporary and expire
//! `tempWorldDeleteTime` ms after their last shutdown), world properties,
//! `spawningEnabled`, and the universe flag actions applied at creation.
//!
//! Idle worlds of every kind (no clients) are unloaded by the housekeeping
//! pass, like Vanilla's `shutdownInactiveWorlds` stops planets, client ships
//! and instances alike: an empty planet stops simulating and a ship upgrade
//! bought away from the ship is applied when the ship next loads.

use super::service::W2Services;
use crate::game::{InstanceWorldId, WorldId};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as JsonValue};
use std::{collections::{BTreeMap, BTreeSet}, path::PathBuf, sync::{Arc, Mutex}, time::{SystemTime, UNIX_EPOCH}};

const TEMP_INDEX_FILE: &str = "tempworlds.index.json";
/// `BeamUpRuleNames`.
const BEAM_UP_RULE_NAMES: [&str; 4] = ["Nowhere", "Surface", "Anywhere", "AnywhereWithWarning"];

pub struct InstanceRegistry {
    directory: PathBuf,
    config: Option<Arc<JsonValue>>,
    /// world key -> (reference ms: creation or last shutdown, delete time ms).
    temp: Mutex<BTreeMap<String, (u64, u64)>>,
    /// Per-World creation locks. Vanilla builds each World in its own
    /// `WorkerPool` promise, so one long generation never blocks logins or
    /// warps to unrelated Worlds.
    creating: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
    /// Loaded Worlds the previous housekeeping pass found without clients.
    idle: Mutex<BTreeSet<String>>,
    /// Temporary Worlds created and not yet loaded (ms of creation). Vanilla
    /// keeps a World in `m_worlds` from its creation promise on, so it
    /// cannot expire while it generates and loads.
    starting: Mutex<BTreeMap<String, u64>>,
}

/// How long a created World may take to load before it can expire anyway.
const STARTING_GRACE_MS: u64 = 300_000;

fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0) }

impl InstanceRegistry {
    pub fn load(directory: PathBuf, config: Option<Arc<JsonValue>>) -> Self {
        let mut temp = BTreeMap::new();
        if let Ok(text) = std::fs::read_to_string(directory.join(TEMP_INDEX_FILE)) {
            match serde_json::from_str::<JsonValue>(&text) {
                Ok(JsonValue::Object(map)) => for (key, value) in map {
                    let n = |i: usize| value.get(i).and_then(JsonValue::as_u64).unwrap_or(0);
                    temp.insert(key, (n(0), n(1)));
                },
                _ => tracing::error!("UniverseServer: Could not load temp world index file"),
            }
        }
        Self { directory, config, temp: Mutex::new(temp), creating: Mutex::new(BTreeMap::new()), idle: Mutex::new(BTreeSet::new()), starting: Mutex::new(BTreeMap::new()) }
    }

    /// The creation lock of one World key (held only while that World is
    /// checked and created).
    pub(super) fn creation_lock(&self, key: &str) -> Result<Arc<Mutex<()>>> {
        let mut locks = self.creating.lock().map_err(|_| anyhow::anyhow!("World creation lock registry poisoned"))?;
        Ok(locks.entry(key.to_owned()).or_insert_with(|| Arc::new(Mutex::new(()))).clone())
    }

    fn save_index(&self, temp: &BTreeMap<String, (u64, u64)>) {
        let value: serde_json::Map<String, JsonValue> = temp.iter().map(|(k, (a, b))| (k.clone(), json!([a, b]))).collect();
        if let Err(error) = std::fs::create_dir_all(&self.directory)
            .map_err(anyhow::Error::from)
            .and_then(|_| crate::world::writeback::atomic_write(&self.directory.join(TEMP_INDEX_FILE),
                &serde_json::to_vec_pretty(&JsonValue::Object(value))?)) {
            tracing::warn!(%error, "temp world index could not be saved");
        }
    }

    /// The universe storage directory.
    pub fn directory(&self) -> &std::path::Path { &self.directory }

    /// `/instance_worlds.config:<instance>`.
    pub fn instance_config(&self, instance: &str) -> Option<&JsonValue> {
        self.config.as_deref()?.get(instance)
    }
}

impl W2Services {
    /// Make `world` loadable: existing Rust worlds pass; instance worlds are
    /// created (or re-created when a temporary world is unindexed) from
    /// `/instance_worlds.config`. Returns false for unknown worlds.
    pub fn ensure_world(&self, world: &str) -> Result<bool> {
        let key = super::canonical_world_key(world)?;
        let id = match WorldId::parse(&key)? {
            WorldId::Instance(id) => id,
            WorldId::Celestial(_) => return self.ensure_celestial_world(&key),
            _ => return Ok(self.repository().exists(&key)),
        };
        let instances = self.instances();
        let Some(config) = instances.instance_config(&id.instance).cloned() else {
            return Ok(self.repository().exists(&key));
        };
        let persistent = config.get("persistent").and_then(JsonValue::as_bool).unwrap_or(false);
        // Fast path before any lock: a running World is ready.
        if self.repository().exists(&key) && self.is_world_loaded(&key)? { return Ok(true); }
        let lock = instances.creation_lock(&key)?;
        let _creating = lock.lock().map_err(|_| anyhow::anyhow!("instance creation lock poisoned"))?;
        if self.repository().exists(&key) {
            if persistent {
                if self.is_world_loaded(&key)? { return Ok(true); }
                // instanceWorldPromise: a persistent World that cannot be
                // loaded is renamed to `<file>.<ms>.fail` and created anew.
                match self.repository().load_metadata(&key)
                    .and_then(|_| self.repository().load_generation_manifest(&key)?
                        .with_context(|| format!("World '{key}' has no Generation.json")))
                {
                    Ok(_) => return Ok(true),
                    Err(error) => {
                        tracing::error!(world = %key, error = %format!("{error:#}"),
                            "UniverseServer: Could not load persistent unique instance world, removing!");
                        let moved = self.repository().quarantine_world(&key, now_ms())?;
                        tracing::warn!(world = %key, path = %moved.display(), "corrupt persistent instance World moved aside");
                    }
                }
            } else {
                let indexed = instances.temp.lock().map_err(|_| anyhow::anyhow!("temp index poisoned"))?.contains_key(&key);
                if indexed { return Ok(true); }
                // Unindexed temporary world: removed and re-created.
                if self.is_world_loaded(&key)? { return Ok(true); }
                tracing::info!(world = %key, "UniverseServer: Removing unindexed temporary world");
                self.repository().delete_world(&key)?;
            }
        }
        self.create_instance_world(&key, &id, &config)?;
        if !persistent {
            let delete_time = config.get("tempWorldDeleteTime").and_then(JsonValue::as_u64).unwrap_or(0);
            let mut temp = instances.temp.lock().map_err(|_| anyhow::anyhow!("temp index poisoned"))?;
            temp.insert(key.clone(), (now_ms(), delete_time));
            instances.save_index(&temp);
            instances.starting.lock().map_err(|_| anyhow::anyhow!("starting World set poisoned"))?.insert(key.clone(), now_ms());
        }
        Ok(true)
    }

    fn create_instance_world(&self, key: &str, id: &InstanceWorldId, config: &JsonValue) -> Result<()> {
        let root = self.root().clone();
        // instanceWorldPromise: `getUInt("seed")` casts a signed seed to its
        // 64-bit pattern (and truncates a float); no seed draws a random one.
        let seed = match config.get("seed") {
            Some(seed) => crate::assets::star_json::star_uint_cast(seed).context("instance world 'seed'")?,
            None => crate::worldgen::random::process_u64(),
        };
        let world_type = config.get("type").and_then(JsonValue::as_str).context("instance world requires 'type'")?;
        // `BeamUpRuleNames.getLeft` throws on an unknown rule.
        let beam_up_rule = match config.get("beamUpRule") {
            None => None,
            Some(rule) => {
                let rule = rule.as_str().context("instance world 'beamUpRule' must be a string")?;
                if !BEAM_UP_RULE_NAMES.contains(&rule) { bail!("instance world: unknown beamUpRule '{rule}'"); }
                Some(rule.to_owned())
            }
        };
        let overrides = crate::worldgen::InstanceWorldOverrides {
            level: id.level,
            beam_up_rule,
            disable_death_drops: config.get("disableDeathDrops").and_then(JsonValue::as_bool).unwrap_or(false),
            // `SkyParameters(worldConfig.get("skyParameters", Json()))`: a
            // missing sky is the default Barren, black sky.
            sky_parameters: crate::worldgen::celestial_sky::sky_parameters_from_config(
                config.get("skyParameters").unwrap_or(&JsonValue::Null))?,
        };
        // currentFlagActionsForInstanceWorld: placeDungeon actions of set flags.
        let extra: Vec<crate::worldgen::ExtraDungeon> = crate::universe::settings::UniverseSettings::global()
            .map(|settings| settings.actions_for_instance(&id.instance)).unwrap_or_default()
            .into_iter().map(|action| match action {
                crate::universe::settings::UniverseFlagAction::PlaceDungeon { dungeon_id, target_position, .. } =>
                    crate::worldgen::ExtraDungeon { dungeon: dungeon_id, position: target_position },
            }).collect();
        tracing::info!(world = %key, world_type, "UniverseServer: Creating instance world");
        let transaction = self.repository().begin_create_transaction(key)?;
        let generated = if world_type.eq_ignore_ascii_case("FloatingDungeon") {
            let dungeon_world = config.get("dungeonWorld").and_then(JsonValue::as_str).context("FloatingDungeon requires 'dungeonWorld'")?;
            crate::worldgen::generate_floating_dungeon_world(&root, key, dungeon_world, seed, &overrides, &extra,
                |sector| transaction.save_sector(sector))?
        } else if world_type.eq_ignore_ascii_case("Terrestrial") {
            let planet_type = config.get("planetType").and_then(JsonValue::as_str).context("Terrestrial requires 'planetType'")?;
            let planet_size = config.get("planetSize").and_then(JsonValue::as_str).context("Terrestrial requires 'planetSize'")?;
            if !extra.is_empty() {
                tracing::warn!(world = %key, "placeDungeon flag actions on terrestrial instance worlds are applied by the runtime placeDungeon pass (pending)");
            }
            let profile = crate::worldgen::PlanetBootstrapProfile {
                format_version: 1,
                display_name: planet_type.to_owned(),
                world_id: key.to_owned(),
                coordinate: [0, 0, 0, 1],
                system_name: String::new(),
                terrestrial_type: planet_type.to_owned(),
                planet_size: planet_size.to_owned(),
                seed,
                export_manifest: String::new(),
            };
            let mut generated = crate::worldgen::generate_bootstrap_planet(profile, &root, self.engine_config(),
                |sector| transaction.save_sector(sector))?;
            let parameters = &mut generated.manifest.client_world_parameters;
            if let Some(level) = id.level { parameters["threatLevel"] = json!(level); }
            if let Some(rule) = &overrides.beam_up_rule { parameters["beamUpRule"] = json!(rule); }
            parameters["disableDeathDrops"] = json!(overrides.disable_death_drops);
            generated.manifest.celestial_parameters = JsonValue::Null;
            generated.manifest.sky_parameters = overrides.sky_parameters.clone();
            generated
        } else if world_type.eq_ignore_ascii_case("Asteroids") {
            bail!("Asteroids instance worlds arrive with the space stage (AsteroidsWorldParameters generator)");
        } else {
            bail!("Unknown world type: '{world_type}'");
        };
        transaction.save_generation_manifest(&generated.manifest)?;
        transaction.commit(&generated.metadata)?;
        Ok(())
    }

    /// UniverseServer::clientConnect: revive warps into non-persistent
    /// instance worlds are expired.
    pub fn revive_target_valid(&self, world: &str) -> bool {
        let Ok(key) = super::canonical_world_key(world) else { return false; };
        match WorldId::parse(&key) {
            Ok(WorldId::Instance(id)) => self.instances().instance_config(&id.instance)
                .and_then(|c| c.get("persistent")).and_then(JsonValue::as_bool).unwrap_or(false)
                && self.repository().exists(&key),
            Ok(_) => self.repository().exists(&key),
            Err(_) => false,
        }
    }

    /// Per-load instance settings (instanceWorldPromise after the WorldServer
    /// exists): worldProperties, `ephemeral`, spawningEnabled.
    pub fn apply_instance_settings(&self, world: &str) -> Result<()> {
        let key = super::canonical_world_key(world)?;
        let WorldId::Instance(id) = WorldId::parse(&key)? else { return Ok(()); };
        let Some(config) = self.instances().instance_config(&id.instance).cloned() else { return Ok(()); };
        let persistent = config.get("persistent").and_then(JsonValue::as_bool).unwrap_or(false);
        let spawning = config.get("spawningEnabled").and_then(JsonValue::as_bool).unwrap_or(true);
        let mut properties: Vec<(String, JsonValue)> = config.get("worldProperties").and_then(JsonValue::as_object)
            .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
        properties.push(("ephemeral".to_owned(), json!(!persistent)));
        self.execute_on_world(&key, move |runtime| {
            for (k, v) in properties { runtime.set_property(k, v); }
            runtime.spawning_enabled = spawning;
            // UniverseServer::createWorld: instances keep their own clock
            // unless `useUniverseClock`.
            runtime.universe_clock_override = Some(config.get("useUniverseClock").and_then(JsonValue::as_bool).unwrap_or(false));
            Ok(())
        })
    }

    /// UniverseServer::processUniverseFlags: placeDungeon actions whose target
    /// instance world is stored or active are applied to it now; worlds not
    /// created yet get them at creation (currentFlagActionsForInstanceWorld).
    pub fn process_universe_flag_actions(&self) -> Result<()> {
        let Some(settings) = crate::universe::settings::UniverseSettings::global() else { return Ok(()) };
        for action in settings.take_pending_actions() {
            let crate::universe::settings::UniverseFlagAction::PlaceDungeon { dungeon_id, target_instance, target_position } = action;
            let key = WorldId::Instance(InstanceWorldId { instance: target_instance, uuid_hex: None, level: None }).to_string();
            if !self.repository().exists(&key) { continue; }
            let fresh = !self.is_world_loaded(&key)?;
            if fresh { self.apply_instance_settings(&key)?; }
            let placed = self.execute_on_world(&key, move |runtime| runtime.place_dungeon(&dungeon_id,
                crate::game::TilePos::new(target_position[0], target_position[1]), Some(0), true))?; // forcePlacement defaults to true
            tracing::info!(world = %key, placed, "universe flag placeDungeon applied");
        }
        Ok(())
    }

    /// shutdownInactiveWorlds + temp world expiry. Worlds without clients
    /// are stopped; temporary worlds expire `tempWorldDeleteTime` ms after
    /// their last shutdown.
    ///
    /// Vanilla skips Worlds a pending warp resolves to. A Flux warp loads its
    /// World first and attaches the client a moment later, so a World is
    /// stopped only when two passes in a row (30 s apart) found it empty.
    pub fn instance_housekeeping(&self, pending_targets: &[String]) -> Result<()> {
        let now = now_ms();
        let mut idle_now = BTreeSet::new();
        let was_idle = std::mem::take(&mut *self.instances().idle.lock().map_err(|_| anyhow::anyhow!("idle world set poisoned"))?);
        for world in self.loaded_world_keys()? {
            if matches!(WorldId::parse(&world), Ok(WorldId::Nowhere) | Err(_)) { continue; }
            if !self.world_clients(&world)?.is_empty() || pending_targets.contains(&world) { continue; }
            if !was_idle.contains(&world) { idle_now.insert(world); continue; }
            tracing::info!(%world, "UniverseServer: Stopping idle world");
            self.unload_world(&world)?;
            let instances = self.instances();
            let mut temp = instances.temp.lock().map_err(|_| anyhow::anyhow!("temp index poisoned"))?;
            if let Some(entry) = temp.get_mut(&world) { entry.0 = now; instances.save_index(&temp); }
        }
        *self.instances().idle.lock().map_err(|_| anyhow::anyhow!("idle world set poisoned"))? = idle_now;
        let instances = self.instances();
        let expired: Vec<String> = {
            let temp = instances.temp.lock().map_err(|_| anyhow::anyhow!("temp index poisoned"))?;
            temp.iter().filter(|(_, (since, delete))| now > since.saturating_add(*delete)).map(|(k, _)| k.clone()).collect()
        };
        let mut starting = instances.starting.lock().map_err(|_| anyhow::anyhow!("starting World set poisoned"))?.clone();
        starting.retain(|world, since| now < since.saturating_add(STARTING_GRACE_MS) && !self.is_world_loaded(world).unwrap_or(false));
        *instances.starting.lock().map_err(|_| anyhow::anyhow!("starting World set poisoned"))? = starting.clone();
        for world in expired {
            if self.is_world_loaded(&world)? || starting.contains_key(&world) { continue; }
            tracing::info!(%world, "UniverseServer: Expiring temporary world");
            self.repository().delete_world(&world)?;
            let mut temp = instances.temp.lock().map_err(|_| anyhow::anyhow!("temp index poisoned"))?;
            temp.remove(&world);
            instances.save_index(&temp);
        }
        Ok(())
    }
}

#[cfg(test)]
mod ani_dev_world_tests {
    /// The AniDevWorld asset mod patches /instance_worlds.config like a
    /// Vanilla mod: a persistent Terrestrial instance with Ani's seed.
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn ani_dev_world_mod_adds_terrestrial_instance() {
        let pak = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let module = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/AniDevWorld");
        let assets = crate::assets::AssetDatabase::discover(&[pak, module], Default::default()).unwrap();
        let config = assets.read_json("/instance_worlds.config").unwrap();
        let ani = &config["AniDevWorld"];
        assert_eq!(ani["type"], "Terrestrial");
        assert_eq!(ani["seed"].as_u64(), Some(4704108147901732113));
        assert_eq!((ani["planetType"].as_str(), ani["planetSize"].as_str()), (Some("garden"), Some("small")));
        assert_eq!(ani["persistent"], true);
        assert_eq!(ani["beamUpRule"], "Surface");
        // Stored signed so Vanilla's JSON reader keeps it; getUInt restores it.
        assert_eq!(crate::assets::star_json::star_uint_cast(&ani["skyParameters"]["seed"]).unwrap(), 18288002442672432728);
        assert!(config.get("outpost").is_some(), "stock instances must remain");
    }
}
