//! UUID-owned combat checkpoints. World actors hold exclusive leases, not copies
//! of independently writable player saves. The shared writeback owns disk I/O.
use crate::{
    entity::{
        model::ServerEntity,
        status::{EphemeralStatusEffect, PersistentStatusEffect, StatusEffectDatabase},
    },
    world::writeback::WriteBackStore,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_RECORD: usize = 1024 * 1024;
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Resource {
    value: f32,
    maximum: Option<f32>,
    locked: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Effect {
    name: String,
    duration: f32,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    version: u32,
    uuid: String,
    mode: i32,
    pub death_at: Option<u64>,
    pub deaths: u64,
    pub revives: u64,
    resources: BTreeMap<String, Resource>,
    persistent: BTreeMap<String, Vec<Value>>,
    effects: Vec<Effect>,
    properties: Map<String, Value>,
}
impl Record {
    fn validate(&self, uuid: &str) -> Result<()> {
        if self.version != 1
            || self.uuid != uuid
            || !(0..=2).contains(&self.mode)
            || self.resources.len() > 256
            || self.effects.len() > 256
            || self.persistent.len() > 256
        {
            bail!("invalid Player combat checkpoint identity/version/shape");
        }
        for resource in self.resources.values() {
            if !resource.value.is_finite()
                || resource.value < 0.0
                || resource
                    .maximum
                    .is_some_and(|m| !m.is_finite() || m < 0.0 || resource.value > m)
            {
                bail!("invalid saved Player resource");
            }
        }
        for effect in &self.effects {
            if !effect.duration.is_finite() || effect.duration < 0.0 || effect.name.is_empty() {
                bail!("invalid saved Player effect");
            }
        }
        if self
            .resources
            .get("health")
            .is_none_or(|r| (r.value <= 0.0) != self.death_at.is_some())
        {
            bail!("inconsistent Player death checkpoint");
        }
        Ok(())
    }
    pub fn capture(&mut self, player: &mut ServerEntity, time: u64) -> Result<bool> {
        let died = player.status.stats.resource("health") <= 0.0 || player.death_event_emitted;
        let newly_dead = died && self.death_at.is_none();
        if newly_dead {
            self.death_at = Some(time);
            self.deaths = self
                .deaths
                .checked_add(1)
                .context("Player death counter exhausted")?;
        }
        if self.death_at.is_some() {
            // Lua/resource resets and a new client snapshot cannot revive a dead
            // record. Only the admitted EntityCreate transition clears the latch.
            player.status.stats.set_resource("health", 0.0)?;
            player.death_event_emitted = true;
        }
        self.resources = player
            .status
            .stats
            .resource_names()
            .map(|name| {
                Ok((
                    name.into(),
                    Resource {
                        value: player.status.stats.resource(name),
                        maximum: player.status.stats.resource_max(name)?,
                        locked: player.status.stats.resource_locked(name)?,
                    },
                ))
            })
            .collect::<Result<_>>()?;
        self.persistent = player
            .status
            .persistent_effect_categories()
            .map(|name| {
                Ok((
                    name.to_owned(),
                    player
                        .status
                        .get_persistent_effects(name)
                        .iter()
                        .map(serde_json::to_value)
                        .collect::<std::result::Result<Vec<_>, _>>()?,
                ))
            })
            .collect::<Result<_>>()?;
        self.effects = player
            .status
            .unique_effects()
            .filter_map(|effect| {
                effect.duration.map(|duration| Effect {
                    name: effect.definition.name.to_string(),
                    duration: duration.max(0.0),
                })
            })
            .collect();
        self.properties = player.status.status_properties.clone();
        player.vitals.health = player.status.stats.resource("health");
        player.vitals.maximum_health = player
            .status
            .stats
            .resource_max("health")?
            .context("Player health has no maximum")?;
        Ok(newly_dead)
    }
    pub fn restore(
        &self,
        player: &mut ServerEntity,
        database: &StatusEffectDatabase,
    ) -> Result<()> {
        let mut status = player.status.clone();
        for (category, effects) in &self.persistent {
            // The current inventory has already supplied its validated armor.
            if category == "armor" {
                continue;
            }
            let effects = effects
                .iter()
                .map(PersistentStatusEffect::from_json)
                .collect::<Result<Vec<_>>>()?;
            status.set_persistent_effects(database, category, effects)?;
        }
        for effect in &self.effects {
            if effect.duration > 0.0 {
                status.add_ephemeral_effect(
                    database,
                    EphemeralStatusEffect {
                        effect: effect.name.clone(),
                        duration: Some(effect.duration),
                    },
                    None,
                )?;
            }
        }
        for (name, resource) in &self.resources {
            if status.stats.is_resource(name) {
                // StatCollection preserves resource percentages when equipment
                // or asset-derived maxima change. Rejoining must do the same.
                let value = match (resource.maximum, status.stats.resource_max(name)?) {
                    (Some(old), Some(current)) if old > 0.0 && old != current => {
                        ((resource.value as f64 / old as f64) * current as f64) as f32
                    }
                    _ => resource.value,
                };
                status.stats.set_resource(name, value)?;
                status.stats.set_resource_locked(name, resource.locked)?;
            }
        }
        status.status_properties = self.properties.clone();
        player.status = status;
        player.death_event_emitted = self.death_at.is_some();
        player.vitals.health = player.status.stats.resource("health");
        player.vitals.maximum_health = player
            .status
            .stats
            .resource_max("health")?
            .context("Player health has no maximum")?;
        Ok(())
    }
    pub fn revive(
        &mut self,
        player: &mut ServerEntity,
        time: u64,
        delay: u64,
        permadeath: bool,
        permitted_world: bool,
        at_spawn: bool,
    ) -> Result<()> {
        let death = self.death_at.context("cannot revive a living Player")?;
        if permadeath {
            bail!("permadeath Player cannot revive");
        }
        if !permitted_world || !at_spawn {
            bail!("Player revive requires an admitted respawn World and spawn position");
        }
        if time < death.saturating_add(delay) {
            bail!("Player revive arrived before asset-defined delay");
        }
        player.status.stats.reset_all_resources()?;
        player.status.clear_ephemeral_effects();
        player.death_event_emitted = false;
        player.script_failed = false;
        self.death_at = None;
        self.revives = self
            .revives
            .checked_add(1)
            .context("Player revive counter exhausted")?;
        self.capture(player, time)?;
        Ok(())
    }
}
#[derive(Default)]
struct Claims {
    sequence: u64,
    owners: BTreeMap<String, u64>,
}
pub struct LifecycleStore {
    path: Arc<dyn Fn(&str) -> Result<PathBuf> + Send + Sync>,
    writeback: Arc<WriteBackStore>,
    claims: Mutex<Claims>,
}
impl LifecycleStore {
    pub fn new(
        inventories: Arc<crate::item::PlayerInventoryService>,
        writeback: Arc<WriteBackStore>,
    ) -> Arc<Self> {
        Arc::new(Self {
            path: Arc::new(move |uuid| inventories.combat_path(uuid)),
            writeback,
            claims: Mutex::new(Claims::default()),
        })
    }
    pub fn claim(
        self: &Arc<Self>,
        uuid: &str,
        mode: i32,
        player: &mut ServerEntity,
    ) -> Result<Lease> {
        let uuid = uuid.trim().to_ascii_lowercase();
        let path = (self.path)(&uuid)?;
        self.claim_path(&uuid, mode, player, path)
    }
    fn claim_path(
        self: &Arc<Self>,
        uuid: &str,
        mode: i32,
        player: &mut ServerEntity,
        path: PathBuf,
    ) -> Result<Lease> {
        let mut claims = self
            .claims
            .lock()
            .map_err(|_| anyhow::anyhow!("Player lifecycle registry poisoned"))?;
        if claims.owners.contains_key(uuid) {
            bail!("Player UUID already has a live combat owner");
        }
        let exists = self.writeback.contains(&path) || path.exists();
        let record = if exists {
            let bytes = self.writeback.read(&path)?;
            if bytes.len() > MAX_RECORD {
                bail!("oversized Player combat checkpoint");
            }
            let record: Record = serde_json::from_slice(&bytes)
                .inspect_err(|_| {
                    let _ = self.writeback.discard_clean(&path);
                })
                .context("decode Player combat checkpoint")?;
            record.validate(uuid)?;
            if record.mode != mode {
                bail!("Player mode differs from saved combat identity");
            }
            record
        } else {
            let mut record = Record {
                version: 1,
                uuid: uuid.into(),
                mode,
                death_at: None,
                deaths: 0,
                revives: 0,
                resources: BTreeMap::new(),
                persistent: BTreeMap::new(),
                effects: Vec::new(),
                properties: Map::new(),
            };
            record.capture(player, now_millis())?;
            record.validate(uuid)?;
            record
        };
        claims.sequence = claims
            .sequence
            .checked_add(1)
            .context("Player lease sequence exhausted")?;
        let token = claims.sequence;
        claims.owners.insert(uuid.into(), token);
        Ok(Lease {
            store: self.clone(),
            token,
            path,
            record,
            committed: false,
        })
    }
}
pub struct Lease {
    store: Arc<LifecycleStore>,
    token: u64,
    path: PathBuf,
    pub record: Record,
    pub committed: bool,
}
impl Lease {
    pub fn checkpoint(&mut self, player: &mut ServerEntity) -> Result<()> {
        self.record.capture(player, now_millis())?;
        self.record.validate(&self.record.uuid)?;
        let bytes = serde_json::to_vec(&self.record)?;
        if bytes.len() > MAX_RECORD {
            bail!("oversized Player combat checkpoint");
        }
        let claims = self
            .store
            .claims
            .lock()
            .map_err(|_| anyhow::anyhow!("Player lifecycle registry poisoned"))?;
        if claims.owners.get(&self.record.uuid) != Some(&self.token) {
            bail!("stale Player combat lease");
        }
        drop(claims);
        self.store
            .writeback
            .write_with_priority(&self.path, bytes, 0)?;
        self.committed = true;
        Ok(())
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(mut claims) = self.store.claims.lock() {
            if claims.owners.get(&self.record.uuid) == Some(&self.token) {
                claims.owners.remove(&self.record.uuid);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::status::StatusControllerState;
    fn player() -> ServerEntity {
        let mut player = crate::entity::creature::tests::sample_entity();
        player.status = StatusControllerState::from_config(&serde_json::json!({"resources":{
            "health":{"maxValue":100,"initialValue":100},
            "energy":{"maxValue":50,"initialValue":50},
            "food":{"maxValue":100,"initialValue":100}}}))
        .unwrap();
        player.death_event_emitted = false;
        player
    }
    fn record(player: &mut ServerEntity) -> Record {
        let mut record = Record {
            version: 1,
            uuid: "abc".into(),
            mode: 0,
            death_at: None,
            deaths: 0,
            revives: 0,
            resources: Default::default(),
            persistent: Default::default(),
            effects: Default::default(),
            properties: Default::default(),
        };
        record.capture(player, 1000).unwrap();
        record
    }
    fn store(dir: &std::path::Path) -> Arc<LifecycleStore> {
        let root = dir.to_owned();
        Arc::new(LifecycleStore {
            path: Arc::new(move |uuid| Ok(root.join(format!("{uuid}.combat.json")))),
            writeback: WriteBackStore::new(65536, true, std::time::Duration::from_secs(600))
                .unwrap(),
            claims: Mutex::new(Claims::default()),
        })
    }
    fn temp() -> PathBuf {
        std::env::temp_dir().join(format!(
            "flux-combat-{}-{}",
            crate::runtime::process_id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }
    #[test]
    fn resources_and_locks_restore_without_trusting_new_client_health() {
        let mut old = player();
        old.status.stats.set_resource("health", 27.0).unwrap();
        old.status.stats.set_resource("energy", 12.0).unwrap();
        old.status
            .stats
            .set_resource_locked("energy", true)
            .unwrap();
        let saved = record(&mut old);
        let mut fresh = player();
        saved
            .restore(&mut fresh, &StatusEffectDatabase::default())
            .unwrap();
        assert_eq!(fresh.status.stats.resource("health"), 27.0);
        assert_eq!(fresh.status.stats.resource("energy"), 12.0);
        assert!(fresh.status.stats.resource_locked("energy").unwrap());
    }
    #[test]
    fn changed_equipment_maximum_preserves_saved_resource_percentage() {
        let mut old = player();
        old.status.stats.set_resource("health", 27.0).unwrap();
        let saved = record(&mut old);
        let mut fresh = player();
        fresh.status = StatusControllerState::from_config(&serde_json::json!({"resources":{
            "health":{"maxValue":200,"initialValue":200}}}))
        .unwrap();
        saved
            .restore(&mut fresh, &StatusEffectDatabase::default())
            .unwrap();
        assert_eq!(fresh.status.stats.resource("health"), 54.0);
    }
    #[test]
    fn death_latches_once_and_cannot_be_cleared_by_lua_or_reconnect() {
        let mut p = player();
        let mut saved = record(&mut p);
        p.status.stats.set_resource("health", 0.0).unwrap();
        assert!(saved.capture(&mut p, 2000).unwrap());
        p.status.stats.reset_resource("health").unwrap();
        assert!(!saved.capture(&mut p, 3000).unwrap());
        assert_eq!(p.status.stats.resource("health"), 0.0);
        assert_eq!(saved.deaths, 1);
        assert_eq!(saved.death_at, Some(2000));
        let mut fresh = player();
        saved
            .restore(&mut fresh, &StatusEffectDatabase::default())
            .unwrap();
        assert!(fresh.death_event_emitted);
        assert_eq!(fresh.status.stats.resource("health"), 0.0);
    }
    #[test]
    fn revive_checks_time_world_spawn_and_permadeath_then_resets_once() {
        let mut p = player();
        p.status.stats.set_resource("health", 0.0).unwrap();
        let mut saved = record(&mut p);
        assert!(saved.revive(&mut p, 5999, 5000, false, true, true).is_err());
        assert!(saved.revive(&mut p, 6000, 5000, true, true, true).is_err());
        assert!(saved
            .revive(&mut p, 6000, 5000, false, false, true)
            .is_err());
        assert!(saved
            .revive(&mut p, 6000, 5000, false, true, false)
            .is_err());
        assert_eq!(saved.revives, 0);
        assert_eq!(p.status.stats.resource("health"), 0.0);
        saved.revive(&mut p, 6000, 5000, false, true, true).unwrap();
        assert_eq!(p.status.stats.resource("health"), 100.0);
        assert!(!p.death_event_emitted);
        assert_eq!(saved.revives, 1);
        assert!(saved.revive(&mut p, 7000, 5000, false, true, true).is_err());
    }
    #[test]
    fn world_handoff_is_exclusive_and_restart_reads_latest_checkpoint() {
        let dir = temp();
        let service = store(&dir);
        let mut p = player();
        let mut lease = service.claim("abc", 0, &mut p).unwrap();
        assert!(service.claim("abc", 0, &mut player()).is_err());
        p.status.stats.set_resource("health", 31.0).unwrap();
        lease.checkpoint(&mut p).unwrap();
        drop(lease);
        let mut next = service.claim("abc", 0, &mut player()).unwrap();
        let mut fresh = player();
        next.record
            .restore(&mut fresh, &StatusEffectDatabase::default())
            .unwrap();
        assert_eq!(fresh.status.stats.resource("health"), 31.0);
        fresh.status.stats.set_resource("health", 17.0).unwrap();
        next.checkpoint(&mut fresh).unwrap();
        drop(next);
        service.writeback.flush().unwrap();
        drop(service);
        let service = store(&dir);
        let lease = service.claim("abc", 0, &mut player()).unwrap();
        lease
            .record
            .restore(&mut fresh, &StatusEffectDatabase::default())
            .unwrap();
        assert_eq!(fresh.status.stats.resource("health"), 17.0);
        drop(lease);
        drop(service);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn stale_lease_cannot_overwrite_or_release_new_owner() {
        let dir = temp();
        let service = store(&dir);
        let mut p = player();
        let mut lease = service.claim("abc", 0, &mut p).unwrap();
        service
            .claims
            .lock()
            .unwrap()
            .owners
            .insert("abc".into(), lease.token + 1);
        assert!(lease.checkpoint(&mut p).is_err());
        drop(lease);
        assert!(service.claims.lock().unwrap().owners.contains_key("abc"));
        drop(service);
    }
    #[test]
    fn rejected_admission_does_not_replace_previous_checkpoint() {
        let dir = temp();
        let service = store(&dir);
        let mut p = player();
        let mut lease = service.claim("abc", 0, &mut p).unwrap();
        p.status.stats.set_resource("health", 27.0).unwrap();
        lease.checkpoint(&mut p).unwrap();
        drop(lease);
        let mut pending = service.claim("ABC", 0, &mut player()).unwrap();
        assert!(service.claim("abc", 0, &mut player()).is_err());
        pending.record.resources.get_mut("health").unwrap().value = 100.0;
        drop(pending);
        let lease = service.claim("abc", 0, &mut player()).unwrap();
        lease
            .record
            .restore(&mut p, &StatusEffectDatabase::default())
            .unwrap();
        assert_eq!(p.status.stats.resource("health"), 27.0);
        drop(lease);
        drop(service);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn failed_disk_checkpoint_retains_readable_latest_health() {
        let dir = temp();
        std::fs::write(&dir, b"blocked directory").unwrap();
        let service = store(&dir);
        let mut p = player();
        let mut lease = service.claim("abc", 0, &mut p).unwrap();
        p.status.stats.set_resource("health", 29.0).unwrap();
        lease.checkpoint(&mut p).unwrap();
        assert!(service.writeback.flush().is_err());
        assert!(service.claim("abc", 0, &mut player()).is_err());
        drop(lease);
        let lease = service.claim("abc", 0, &mut player()).unwrap();
        lease
            .record
            .restore(&mut p, &StatusEffectDatabase::default())
            .unwrap();
        assert_eq!(p.status.stats.resource("health"), 29.0);
        std::fs::remove_file(&dir).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        service.writeback.flush().unwrap();
        drop(lease);
        drop(service);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn corrupt_checkpoint_fails_closed_without_leaking_a_claim() {
        let dir = temp();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("abc.combat.json"), b"{}").unwrap();
        let service = store(&dir);
        assert!(service.claim("abc", 0, &mut player()).is_err());
        assert!(service.claims.lock().unwrap().owners.is_empty());
        std::fs::remove_file(dir.join("abc.combat.json")).unwrap();
        let lease = service.claim("abc", 0, &mut player()).unwrap();
        drop(lease);
        drop(service);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn mode_changes_and_inconsistent_death_records_are_rejected() {
        let dir = temp();
        let service = store(&dir);
        let mut p = player();
        let mut lease = service.claim("abc", 0, &mut p).unwrap();
        lease.checkpoint(&mut p).unwrap();
        drop(lease);
        assert!(service.claim("abc", 2, &mut player()).is_err());
        let mut saved = record(&mut p);
        saved.death_at = Some(1000);
        assert!(saved.validate("abc").is_err());
        saved.death_at = None;
        saved.resources.get_mut("health").unwrap().value = f32::INFINITY;
        assert!(saved.validate("abc").is_err());
        drop(service);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
