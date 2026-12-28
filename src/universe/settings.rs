//! Vanilla `UniverseSettings`: universe-wide flags and the flag
//! actions configured in `/universeflags.config`.
//!
//! Flags are set by `world.setUniverseFlag` (server scripts) and by the
//! `universe.setFlag` client-context RPC (`player.setUniverseFlag`). Setting
//! a new flag queues its configured actions (`pullPendingFlagActions`); the
//! UniverseServer applies `placeDungeon` actions to instance worlds (stage 4
//! instance worlds consume `take_pending_actions` / `actions_for_instance`).
//!
//! Storage: `<universe>/universe-flags.json` (`{"flags": [...]}`), written
//! atomically on every change (flags change a handful of times per playthrough).

use crate::world::writeback::WriteBackStore;
use crate::assets::AssetDatabase;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as JsonValue};
use std::{collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}, sync::{Arc, Mutex, OnceLock}, time::{Duration, Instant}};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, PartialEq)]
pub enum UniverseFlagAction {
    /// `PlaceDungeonFlagAction`.
    PlaceDungeon { dungeon_id: String, target_instance: String, target_position: [i32; 2] },
}

fn parse_action(json: &JsonValue) -> Result<UniverseFlagAction> {
    let kind = json.get("type").and_then(JsonValue::as_str).context("universe flag action requires 'type'")?;
    if kind != "placeDungeon" { bail!("Unsupported universe flag action type {kind}"); }
    let s = |k: &str| json.get(k).and_then(JsonValue::as_str).map(str::to_owned).with_context(|| format!("placeDungeon requires '{k}'"));
    let p = json.get("targetPosition").and_then(JsonValue::as_array).context("placeDungeon requires 'targetPosition'")?;
    let n = |i: usize| p.get(i).and_then(JsonValue::as_f64).map(|v| v as i32).context("targetPosition must be [x, y]");
    Ok(UniverseFlagAction::PlaceDungeon { dungeon_id: s("dungeonId")?, target_instance: s("targetInstance")?, target_position: [n(0)?, n(1)?] })
}

#[derive(Default)]
struct Inner {
    flags: BTreeSet<String>,
    pending: Vec<UniverseFlagAction>,
    /// `UniverseServer::m_universeClock`: time at `clock_started`.
    clock_base: f64,
    clock_started: Option<Instant>,
    clock_saved: Option<Instant>,
}

impl Inner {
    fn time(&self) -> f64 {
        self.clock_base + self.clock_started.map_or(0.0, |started| started.elapsed().as_secs_f64())
    }
}

pub struct UniverseSettings {
    path: Option<PathBuf>,
    actions: BTreeMap<String, Vec<UniverseFlagAction>>,
    /// `/universe_server.config:clockUpdatePacketInterval`.
    clock_update_interval: Duration,
    /// `UniverseServer::m_pause`: Worlds do not update while it is set.
    paused: AtomicBool,
    /// Writes the clock with everything else the server saves.
    storage: OnceLock<Arc<WriteBackStore>>,
    inner: Mutex<Inner>,
}

static GLOBAL: OnceLock<Arc<UniverseSettings>> = OnceLock::new();

/// `UniverseServer::loadSettings` of a Vanilla universe put into the universe
/// directory (`universe.dat`: flags, time, uuid). Flux reads it only while it
/// has no settings of its own; `None` without the file.
pub fn vanilla_universe_settings(universe_directory: &Path) -> Result<Option<JsonValue>> {
    let path = universe_directory.join("universe.dat");
    if !path.exists() { return Ok(None); }
    let store = crate::world::vanilla_storage::VersionedJson::read_file(&path)?;
    if store.identifier != "UniverseSettings" { bail!("{} holds {}, not UniverseSettings", path.display(), store.identifier); }
    Ok(Some(store.content))
}

impl UniverseSettings {
    pub fn load(path: Option<PathBuf>, assets: Option<&AssetDatabase>) -> Result<Self> {
        let mut actions = BTreeMap::new();
        if let Some(config) = assets.and_then(|a| a.read_json("/universeflags.config").ok()) {
            for (flag, entry) in config.as_object().into_iter().flatten() {
                let list = entry.get("actions").and_then(JsonValue::as_array).cloned().unwrap_or_default();
                actions.insert(flag.clone(), list.iter().map(parse_action).collect::<Result<Vec<_>>>()?);
            }
        }
        let clock_update_interval = Duration::from_millis(assets.and_then(|a| a.read_json("/universe_server.config").ok())
            .and_then(|config| config.get("clockUpdatePacketInterval").and_then(JsonValue::as_u64)).unwrap_or(500));
        let mut flags = BTreeSet::new();
        let mut clock_base = 0.0;
        let stored = match path.as_ref() {
            Some(path) if path.exists() => {
                let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
                Some(serde_json::from_str::<JsonValue>(&text).with_context(|| format!("parse {}", path.display()))?)
            }
            Some(path) => path.parent().map(vanilla_universe_settings).transpose()?.flatten(),
            None => None,
        };
        if let Some(value) = stored {
            flags.extend(value.get("flags").and_then(JsonValue::as_array).into_iter().flatten()
                .filter_map(JsonValue::as_str).map(str::to_owned));
            // Vanilla universe.dat `time`; absent in files written before alpha.47.
            clock_base = value.get("time").and_then(JsonValue::as_f64).filter(|time| time.is_finite() && *time >= 0.0).unwrap_or(0.0);
        }
        let now = Instant::now();
        Ok(Self { path, actions, clock_update_interval, paused: AtomicBool::new(false), storage: OnceLock::new(), inner: Mutex::new(Inner {
            flags, pending: Vec::new(), clock_base, clock_started: Some(now), clock_saved: Some(now),
        }) })
    }

    /// Install the process-wide settings (first call wins).
    pub fn install(settings: Self) -> Arc<Self> { GLOBAL.get_or_init(|| Arc::new(settings)).clone() }
    pub fn global() -> Option<&'static Arc<Self>> { GLOBAL.get() }
    /// Save the running clock at every checkpoint of `storage`.
    pub fn save_with(&self, storage: Arc<WriteBackStore>) { let _ = self.storage.set(storage); }

    /// Process-wide `UniverseServer::universeClock()->time()`; `None` when
    /// no universe is installed (unit tests, tools).
    pub fn global_time() -> Option<f64> { GLOBAL.get().map(|settings| settings.time()) }

    /// `UniverseServer::setPause`: Worlds and the universe clock stand still.
    /// Returns whether anything changed.
    pub fn set_paused(&self, paused: bool) -> bool {
        if self.paused.swap(paused, Ordering::AcqRel) == paused { return false; }
        if let Ok(mut inner) = self.inner.lock() {
            inner.clock_base = inner.time();
            inner.clock_started = (!paused).then(Instant::now);
        }
        true
    }

    /// Whether the process-wide universe is paused.
    pub fn is_paused() -> bool {
        GLOBAL.get().is_some_and(|settings| settings.paused.load(Ordering::Acquire))
    }

    pub fn clock_update_interval(&self) -> Duration { self.clock_update_interval }

    /// `Clock::adjustTime` on the universe clock (`/timewarp`).
    pub fn adjust_time(&self, seconds: f64) {
        if let Ok(mut inner) = self.inner.lock() { inner.clock_base += seconds; }
    }

    /// Universe clock in seconds. It runs while the server runs, whether or
    /// not any World is loaded. World ticks ask for it, so this hands the
    /// time to the storage thread (once a second) and never writes a file.
    pub fn time(&self) -> f64 {
        let Ok(mut inner) = self.inner.lock() else { return 0.0 };
        let time = inner.time();
        if self.storage.get().is_some() && inner.clock_saved.is_none_or(|saved| saved.elapsed() >= Duration::from_secs(1)) {
            inner.clock_saved = Some(Instant::now());
            // Under the lock: a flag set meanwhile must not be overwritten.
            if let Err(error) = self.stage(&inner.flags, time) {
                tracing::warn!(error = %format!("{error:#}"), "universe clock could not be saved");
            }
        }
        time
    }

    /// `UniverseServer::saveSettings` (flags + clock).
    pub fn save(&self) -> Result<()> {
        {
            let inner = self.inner.lock().map_err(|_| anyhow::anyhow!("universe settings poisoned"))?;
            self.stage(&inner.flags, inner.time())?;
        }
        if let Some(storage) = self.storage.get() { storage.flush()?; }
        Ok(())
    }

    /// Without a storage thread (tools, tests) this writes at once.
    fn stage(&self, flags: &BTreeSet<String>, time: f64) -> Result<()> {
        let Some(path) = &self.path else { return Ok(()) };
        let bytes = serde_json::to_vec_pretty(&json!({"flags": flags, "time": time}))?;
        match self.storage.get() {
            Some(storage) => storage.write(path, bytes),
            None => crate::world::writeback::atomic_write(path, &bytes),
        }
    }

    pub fn flags(&self) -> Vec<String> { self.inner.lock().map(|i| i.flags.iter().cloned().collect()).unwrap_or_default() }
    pub fn is_set(&self, flag: &str) -> bool { self.inner.lock().is_ok_and(|i| i.flags.contains(flag)) }

    /// `UniverseSettings::setFlag`.
    pub fn set_flag(&self, flag: &str) -> Result<bool> {
        {
            let mut inner = self.inner.lock().map_err(|_| anyhow::anyhow!("universe settings poisoned"))?;
            if !inner.flags.insert(flag.to_owned()) { return Ok(false); }
            tracing::info!(flags = ?inner.flags, "Universe flags set");
            match self.actions.get(flag) {
                Some(actions) => inner.pending.extend(actions.iter().cloned()),
                None => tracing::info!(flag, "No actions configured for universe flag"),
            }
        }
        // Story progress: on disk at once.
        self.save()?;
        Ok(true)
    }

    /// `UniverseSettings::resetFlags`.
    pub fn reset_flags(&self) -> Result<()> {
        self.inner.lock().map_err(|_| anyhow::anyhow!("universe settings poisoned"))?.flags.clear();
        self.save()
    }

    /// `pullPendingFlagActions`.
    pub fn take_pending_actions(&self) -> Vec<UniverseFlagAction> {
        self.inner.lock().map(|mut i| std::mem::take(&mut i.pending)).unwrap_or_default()
    }

    /// `currentFlagActionsForInstanceWorld`: actions of every set flag
    /// targeting `instance` (applied when that instance world is created).
    pub fn actions_for_instance(&self, instance: &str) -> Vec<UniverseFlagAction> {
        let Ok(inner) = self.inner.lock() else { return Vec::new() };
        inner.flags.iter().filter_map(|f| self.actions.get(f)).flatten()
            .filter(|a| matches!(a, UniverseFlagAction::PlaceDungeon { target_instance, .. } if target_instance == instance))
            .cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_paused_universe_clock_stands_still_and_goes_on_from_there() {
        let settings = UniverseSettings::load(None, None).unwrap();
        settings.adjust_time(100.0);
        assert!(settings.set_paused(true));
        assert!(!settings.set_paused(true));
        let stopped = settings.time();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(settings.time(), stopped);
        assert!(settings.set_paused(false));
        std::thread::sleep(Duration::from_millis(30));
        assert!(settings.time() > stopped && settings.time() < stopped + 5.0);
    }

    #[test]
    fn a_vanilla_universe_keeps_its_uuid_flags_and_time() {
        use crate::{network::protocol::data_stream::DataWriter, world::vanilla_storage::VersionedJson};
        let dir = std::env::temp_dir().join(format!("flux-vanilla-universe-{}", crate::runtime::process_id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut writer = DataWriter::new();
        VersionedJson { identifier: "UniverseSettings".into(), version: Some(5), content: json!({
            "flags": ["outpost_mission1"], "time": 1234.5, "uuid": "eafe62c54acd17c2cf483ff2569a5e96",
        }) }.write(&mut writer).unwrap();
        std::fs::write(dir.join("universe.dat"), [b"SBVJ01".as_slice(), &writer.into_inner()].concat()).unwrap();
        let settings = UniverseSettings::load(Some(dir.join("universe-flags.json")), None).unwrap();
        assert!(settings.is_set("outpost_mission1") && settings.time() >= 1234.5);
        for _ in 0..2 {
            let uuid = crate::session::load_or_create_server_uuid(&dir, "").unwrap();
            assert_eq!(crate::session::uuid_hex(uuid), "eafe62c54acd17c2cf483ff2569a5e96");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn flags_persist_and_queue_actions() {
        let dir = std::env::temp_dir().join(format!("flux-uflags-{}", crate::runtime::process_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("universe-flags.json");
        let mut settings = UniverseSettings::load(Some(path.clone()), None).unwrap();
        assert!(settings.time() < 1.0);
        settings.actions.insert("outpost".into(), vec![parse_action(&json!({"type": "placeDungeon",
            "dungeonId": "d", "targetInstance": "outpost", "targetPosition": [1, 2]})).unwrap()]);
        assert!(settings.set_flag("outpost").unwrap());
        assert!(!settings.set_flag("outpost").unwrap());
        assert_eq!(settings.take_pending_actions().len(), 1);
        assert_eq!(settings.actions_for_instance("outpost").len(), 1);
        let reloaded = UniverseSettings::load(Some(path.clone()), None).unwrap();
        assert!(reloaded.is_set("outpost"));
        // The clock continues from the saved time.
        settings.inner.lock().unwrap().clock_base = 500.0;
        settings.save().unwrap();
        let reloaded = UniverseSettings::load(Some(dir.join("universe-flags.json")), None).unwrap();
        assert!(reloaded.is_set("outpost") && reloaded.time() >= 500.0 && reloaded.time() < 501.0);
        // With a storage thread the clock is written by its checkpoint only.
        let store = WriteBackStore::new(1 << 16, false, Duration::from_secs(3600)).unwrap();
        settings.save_with(store.clone());
        let on_disk = || std::fs::read_to_string(dir.join("universe-flags.json")).unwrap();
        let before = on_disk();
        settings.inner.lock().unwrap().clock_saved = None;
        settings.time();
        assert_eq!(on_disk(), before);
        store.flush().unwrap();
        assert_ne!(on_disk(), before);
        // A story flag does not wait for it.
        assert!(settings.set_flag("later").unwrap());
        assert!(on_disk().contains("later"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
