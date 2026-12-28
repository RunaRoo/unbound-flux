//! Rust-owned Player combat state. Damage rules are asset Lua, not hardcoded HP math.
use crate::{entity::{model::{EntityBody, EntityVitals, EntityTransform, EntityHandle, ServerEntity, ServerEntitySpec,
    ServerEntityClass}, movement::ActorMovementProfile, status::{StatusControllerState, StatusEffectDatabase, PersistentStatusEffect},
    ai::{EntityBrain, BrainKind, BrainProfile}}, game::{EntityId, Vec2, WorldStep}, world::runtime::RustWorldRuntime};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn create_player(world: &RustWorldRuntime, id: i32, mirror: &Value) -> Result<ServerEntity> {
    let root = world.native_root()?;
    let config = root.assets().read_json("/player.config")?;
    let status_config = config.get("statusControllerSettings").context("player.config has no status settings")?;
    // Slave stats already include equipment. Importing them as base stats applies
    // modifiers twice and makes unequipping armor ineffective.
    let mut status = StatusControllerState::from_config(status_config)?;
    sync_armor(&mut status, root.entities().status_effects(), &mirror["armorEffects"])?;
    for (name, value) in mirror["resources"].as_object().context("missing Player resources snapshot")? {
        if status.stats.is_resource(name) { status.stats.set_resource(name, finite(value)?)?; }
    }
    let maximum = status.stats.resource_max("health")?.context("Player health has no maximum")?;
    let defaults = root.assets().read_json("/default_actor_movement.config")?;
    let movement_defaults = root.assets().read_json("/default_movement.config")?;
    let movement = crate::entity::movement::merge_actor_movement_parameters(&defaults,
        mirror.get("movementParameters").or_else(|| config.get("movementParameters")).unwrap_or(&Value::Null))?;
    let movement = ActorMovementProfile::from_merged_configs(&movement, &movement_defaults)?;
    let position = position(mirror)?;
    let bounds = movement.collision_bounds;
    let body = EntityBody { half_width: (bounds[2] - bounds[0]) * 0.5, height: bounds[3] - bounds[1],
        mass: movement.movement.mass, gravity_multiplier: movement.movement.gravity_multiplier,
        walk_speed: movement.walk_speed, run_speed: movement.run_speed, jump_speed: 0.0 };
    let health = status.stats.resource("health");
    ServerEntity::from_spec(EntityHandle { id: EntityId(id), generation: 1 }, ServerEntitySpec {
        class: ServerEntityClass::Player, archetype: Arc::from("player"), parameters: Arc::new(json!({})),
        seed: 0, unique_id: None, transform: EntityTransform { position, velocity: Vec2::new(0.0, 0.0), facing: 1 },
        body, movement, status, script: None, vitals: EntityVitals { health, maximum_health: maximum, invulnerable: false },
        persistent: false, keep_alive: true, activation_radius: 0.0, background_tick_interval: 1,
        brain: EntityBrain::new(BrainKind::Stationary, position, BrainProfile::default()),
    }, WorldStep(world.world_step()))
}

/// Update only the original armor category. Normalize unique effects exactly as
/// StatusController does, so unchanged equipment does not recreate Lua effects.
pub(crate) fn sync_armor(status: &mut StatusControllerState, database: &StatusEffectDatabase,
    value: &Value) -> Result<bool> {
    let mut modifiers = Vec::new();
    let mut unique = std::collections::BTreeSet::new();
    for value in value.as_array().context("missing Player armor effects snapshot")? {
        match PersistentStatusEffect::from_json(value)? {
            PersistentStatusEffect::Modifier(effect) => modifiers.push(PersistentStatusEffect::Modifier(effect)),
            PersistentStatusEffect::Unique(name) => { unique.insert(name); }
        }
    }
    modifiers.extend(unique.into_iter().map(PersistentStatusEffect::Unique));
    if status.get_persistent_effects("armor") == modifiers { return Ok(false); }
    // Unknown asset effects must not partially remove the previous equipment.
    let mut updated = status.clone();
    updated.set_persistent_effects(database, "armor", modifiers)?;
    *status = updated;
    Ok(true)
}

/// The server restores Vanilla admin resources; status scripts still run.
/// This does not serve as a respawn operation for an already dead Player.
pub(crate) fn maintain_admin_resources(player:&mut ServerEntity)->Result<()> {
    if player.death_event_emitted {return Ok(());}
    for name in ["health","energy","food","breath"] {
        if player.status.stats.is_resource(name) {
            player.status.stats.reset_resource(name)?;
            player.status.stats.set_resource_locked(name,false)?;
        }
    }
    Ok(())
}

pub(crate) fn refresh_player(player: &mut ServerEntity, mirror: &Value) -> Result<()> {
    // Client movement is presentation input; it cannot reset Rust health or death.
    player.transform.position = position(mirror)?;
    if let Some(values) = mirror["velocity"].as_array() {
        if values.len() != 2 { bail!("invalid Player velocity"); }
        player.transform.velocity = Vec2::new(finite(&values[0])?, finite(&values[1])?);
    }
    if let Some(on_ground) = mirror["onGround"].as_bool() { player.movement_runtime.on_ground = on_ground; }
    if !mirror["liquidPercentage"].is_null() { player.last_liquid_percentage = finite(&mirror["liquidPercentage"])?; }
    Ok(())
}

fn position(mirror: &Value) -> Result<Vec2<f32>> {
    let values = mirror["position"].as_array().context("missing Player position")?;
    if values.len() != 2 { bail!("invalid Player position"); }
    Ok(Vec2::new(finite(&values[0])?, finite(&values[1])?))
}
fn finite(value: &Value) -> Result<f32> {
    let value = value.as_f64().context("non-numeric Player resource")? as f32;
    if !value.is_finite() { bail!("nonfinite Player resource"); }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn base_status() -> StatusControllerState {
        StatusControllerState::from_config(&json!({
            "stats":{"maxHealth":{"baseValue":100},"protection":{"baseValue":0}},
            "resources":{"health":{"maxStat":"maxHealth","initialPercentage":0.5}}
        })).unwrap()
    }
    #[test]
    fn equipment_is_applied_once_and_unequips_with_health_percentage() {
        let db = StatusEffectDatabase::default();
        let mut status = base_status();
        let armor = json!([{"stat":"maxHealth","amount":100},{"stat":"protection","amount":25}]);
        assert!(sync_armor(&mut status, &db, &armor).unwrap());
        assert_eq!(status.stats.resource_max("health").unwrap(), Some(200.0));
        assert_eq!(status.stats.resource("health"), 100.0);
        assert_eq!(status.stats.stat("protection"), 25.0);
        assert!(!sync_armor(&mut status, &db, &armor).unwrap());
        assert_eq!(status.stats.stat("protection"), 25.0);
        assert!(sync_armor(&mut status, &db, &json!([])).unwrap());
        assert_eq!(status.stats.resource("health"), 50.0);
        assert_eq!(status.stats.stat("protection"), 0.0);
    }
    #[test]
    fn invalid_equipment_preserves_previous_combat_state() {
        let db = StatusEffectDatabase::default();
        let mut status = base_status();
        let armor = json!([{"stat":"protection","amount":25}]);
        sync_armor(&mut status, &db, &armor).unwrap();
        // Vanilla: an unknown unique effect is only warned about
        // (StatusController::addUniqueEffect); the new set still applies.
        assert!(sync_armor(&mut status, &db, &json!(["missing-effect"])).unwrap());
        assert_eq!(status.stats.stat("protection"), 0.0);
        assert!(sync_armor(&mut status, &db, &armor).unwrap());
        assert!(sync_armor(&mut status, &db, &json!([{"stat":"protection","amount":1e100}])).is_err());
        assert_eq!(status.stats.stat("protection"), 25.0);
    }
    #[test]
    fn armor_changes_do_not_revive_dead_players_or_clear_other_categories() {
        let db = StatusEffectDatabase::default();
        let mut status = base_status();
        status.set_persistent_effects(&db, "food", vec![PersistentStatusEffect::from_json(
            &json!({"stat":"protection","amount":3})).unwrap()]).unwrap();
        status.stats.set_resource("health", 0.0).unwrap();
        sync_armor(&mut status, &db, &json!([{"stat":"maxHealth","amount":100}])).unwrap();
        assert_eq!(status.stats.resource("health"), 0.0);
        assert_eq!(status.stats.stat("protection"), 3.0);
        assert_eq!(status.get_persistent_effects("food").len(), 1);
    }
    #[test]
    fn administrator_resources_are_restored_without_reviving_dead_players() {
        let mut player=crate::entity::creature::tests::sample_entity();
        player.status=StatusControllerState::from_config(&json!({"resources":{
            "health":{"maxValue":100,"initialValue":100},"energy":{"maxValue":100,"initialValue":100},
            "food":{"maxValue":100,"initialValue":100},"breath":{"maxValue":100,"initialValue":100}}})).unwrap();
        for name in ["health","energy","food","breath"] {player.status.stats.set_resource(name,1.0).unwrap();}
        maintain_admin_resources(&mut player).unwrap();
        for name in ["health","energy","food","breath"] {assert_eq!(player.status.stats.resource(name),100.0);}
        player.status.stats.set_resource("health",0.0).unwrap();player.death_event_emitted=true;
        maintain_admin_resources(&mut player).unwrap();assert_eq!(player.status.stats.resource("health"),0.0);
    }
    #[test]
    fn client_movement_cannot_resurrect_rust_player() {
        let mut player = crate::entity::creature::tests::sample_entity();
        player.status.stats.set_resource("health", 0.0).unwrap();
        player.vitals.health = 0.0;
        player.death_event_emitted = true;
        refresh_player(&mut player, &json!({"position":[7,8],"velocity":[2,3],
            "onGround":true,"liquidPercentage":0.5,"resources":{"health":100}})).unwrap();
        assert_eq!(player.status.stats.resource("health"), 0.0);
        assert!(player.death_event_emitted);
        assert_eq!(player.transform.position, Vec2::new(7.0,8.0));
        assert_eq!(player.transform.velocity, Vec2::new(2.0,3.0));
    }
    #[test]
    fn rejects_nonfinite_client_movement() {
        let mut player = crate::entity::creature::tests::sample_entity();
        assert!(refresh_player(&mut player, &json!({"position":[1e100,0]})).is_err());
    }
}
