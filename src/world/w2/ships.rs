//! Client ship Worlds (Vanilla `UniverseServer::shipWorldPromise`).
//!
//! Vanilla keeps the ship World in the client's ship chunks; Flux keeps it
//! in its own repository under `ClientShipWorld:<uuid>` (the chunk exchange
//! with the stock client is a separate step). A missing ship World is
//! created from the species' first `speciesShips` structure, with the
//! creation-time ship upgrades and world properties of `shipWorldPromise`.

use super::service::W2Services;
use crate::game::WorldId;
use crate::network::protocol::packets::ShipUpgrades;
use anyhow::{Context, Result};
use serde_json::{json, Value as JsonValue};

/// `ShipUpgrades::apply`.
pub fn apply_ship_upgrades(upgrades: &mut ShipUpgrades, json: &JsonValue) {
    let uint = |k: &str| json.get(k).and_then(JsonValue::as_u64).map(|v| v.min(u64::from(u32::MAX)) as u32);
    let float = |k: &str| json.get(k).and_then(JsonValue::as_f64).map(|v| v as f32);
    if let Some(v) = uint("shipLevel") { upgrades.ship_level = upgrades.ship_level.max(v); }
    if let Some(v) = uint("maxFuel") { upgrades.max_fuel = v; }
    if let Some(v) = uint("crewSize") { upgrades.crew_size = upgrades.crew_size.max(v); }
    if let Some(v) = float("fuelEfficiency") { upgrades.fuel_efficiency = v; }
    if let Some(v) = float("shipSpeed") { upgrades.ship_speed = v; }
    if let Some(list) = json.get("capabilities").and_then(JsonValue::as_array) {
        // StringSet::addAll.
        for capability in list.iter().filter_map(JsonValue::as_str) {
            if !upgrades.capabilities.iter().any(|c| c == capability) { upgrades.capabilities.push(capability.to_owned()); }
        }
        upgrades.capabilities.sort();
    }
}

pub fn ship_world_key(uuid_hex: &str) -> String {
    WorldId::ClientShip { uuid_hex: uuid_hex.to_ascii_lowercase() }.to_string()
}

impl W2Services {
    /// The Player's ship World, created when missing. Returns the World key
    /// and, when it was just created, the ship upgrades `shipWorldPromise`
    /// stores back into the client context.
    pub fn ensure_ship_world(&self, uuid_hex: &str, species: &str, upgrades: &ShipUpgrades) -> Result<(String, Option<ShipUpgrades>)> {
        let key = ship_world_key(uuid_hex);
        // shipWorldPromise runs per client; check before taking this ship's
        // own creation lock so logins never wait on other Worlds.
        if self.repository().exists(&key) { return Ok((key, None)); }
        let lock = self.instances().creation_lock(&key)?;
        let _creating = lock.lock().map_err(|_| anyhow::anyhow!("World creation lock poisoned"))?;
        if self.repository().exists(&key) { return Ok((key, None)); }
        let root = self.root().clone();
        let structure_path = crate::worldgen::species_ship_structure(&root, species)?;
        tracing::info!(world = %key, structure = %structure_path, "UniverseServer: Creating new client ship world");
        let transaction = self.repository().begin_create_transaction(&key)?;
        let generated = crate::worldgen::generate_ship_world(&root, &key, &structure_path, |sector| transaction.save_sector(sector))?;
        transaction.save_generation_manifest(&generated.planet.manifest)?;
        transaction.commit(&generated.planet.metadata)?;

        let mut current = upgrades.clone();
        if let Ok(defaults) = root.assets().read_json("/ships/shipupgrades.config") { apply_ship_upgrades(&mut current, &defaults); }
        apply_ship_upgrades(&mut current, &generated.structure.config_value("shipUpgrades"));
        let properties = vec![
            ("invinciblePlayers".to_owned(), json!(true)),
            ("ship.level".to_owned(), json!(0)),
            ("ship.fuel".to_owned(), json!(0)),
            ("ship.maxFuel".to_owned(), json!(current.max_fuel)),
            ("ship.crewSize".to_owned(), json!(current.crew_size)),
            ("ship.fuelEfficiency".to_owned(), json!(current.fuel_efficiency)),
        ];
        self.execute_on_world(&key, move |runtime| {
            for (k, v) in properties { runtime.set_property(k, v); }
            runtime.spawning_enabled = false;
            runtime.flush()?;
            Ok(())
        }).context("initialize new ship World properties")?;
        Ok((key, Some(current)))
    }

    /// `UniverseServer::updateShips` for one client: when the client's
    /// `shipLevel` passed the World's `ship.level`, each next species ship
    /// structure replaces the central structure and applies its own
    /// `shipUpgrades`; the ship properties always follow the upgrades.
    /// Returns the new upgrades and structure store when the ship changed.
    pub fn update_ship(&self, world: &str, species: &str, upgrades: &ShipUpgrades) -> Result<Option<(ShipUpgrades, JsonValue)>> {
        if !world.starts_with("ClientShipWorld:") { return Ok(None); }
        let root = self.root().clone();
        let structures = crate::worldgen::species_ship_structures(&root, species)?;
        let mut upgrades = upgrades.clone();
        self.execute_on_world(world, move |runtime| {
            let old_level = runtime.world_property("ship.level").and_then(JsonValue::as_u64).unwrap_or(0) as usize;
            let new_level = structures.len().saturating_sub(1).min(upgrades.ship_level as usize);
            let mut store = None;
            for path in structures.iter().take(new_level + 1).skip(old_level + 1) {
                let structure = crate::worldgen::WorldStructure::load(&root, path)?;
                tracing::info!(structure = %path, "UniverseServer: upgrading client ship");
                let structure = runtime.set_central_structure(structure)?;
                apply_ship_upgrades(&mut upgrades, &structure.config_value("shipUpgrades"));
                store = Some(structure.store());
            }
            for (key, value) in [
                ("ship.level", json!(upgrades.ship_level)),
                ("ship.maxFuel", json!(upgrades.max_fuel)),
                ("ship.crewSize", json!(upgrades.crew_size)),
                ("ship.fuelEfficiency", json!(upgrades.fuel_efficiency)),
            ] {
                if runtime.world_property(key) != Some(&value) { runtime.set_property(key.to_owned(), value); }
            }
            if store.is_some() { runtime.flush()?; }
            Ok(store.map(|store| (upgrades, store)))
        })
    }

    /// Per-load ship settings: `setSpawningEnabled(false)` (Vanilla persists
    /// it in the World metadata).
    pub fn apply_ship_settings(&self, world: &str) -> Result<()> {
        if !world.starts_with("ClientShipWorld:") { return Ok(()); }
        self.execute_on_world(world, |runtime| { runtime.spawning_enabled = false; Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ship_upgrades_apply_like_vanilla() {
        let mut upgrades = ShipUpgrades { ship_level: 2, max_fuel: 0, crew_size: 4, fuel_efficiency: 1.0, ship_speed: 0.0, capabilities: vec!["teleport".into()] };
        apply_ship_upgrades(&mut upgrades, &json!({"maxFuel": 1000, "fuelEfficiency": 0.0, "shipSpeed": 15.0}));
        apply_ship_upgrades(&mut upgrades, &json!({"shipLevel": 1, "crewSize": 2, "capabilities": ["planetTravel", "teleport"]}));
        assert_eq!(upgrades.ship_level, 2, "shipLevel only grows");
        assert_eq!(upgrades.crew_size, 4, "crewSize only grows");
        assert_eq!(upgrades.max_fuel, 1000);
        assert_eq!(upgrades.ship_speed, 15.0);
        assert_eq!(upgrades.capabilities, ["planetTravel", "teleport"]);
    }
}
