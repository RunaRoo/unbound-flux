use super::*;
use crate::{assets::{AssetDatabase, AssetDatabaseOptions}, gameplay_lua::{EntityScriptSpec, WorldGameplayLuaFactory}, scripting::backend::LuaBackend, starbound_lua::{dialect::{LuaApiContract, LuaApiDialect}, gameplay::types::ScriptContextKind}};
use serde_json::json;

/// The final creature's destroy/uninit callbacks must commit even when no
/// creature remains to trigger the next entity simulation pass.
#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn final_creature_death_commits_spawn_and_uninit_properties_in_same_tick() {
    let _ = tracing_subscriber::fmt().with_max_level(tracing::Level::WARN).try_init();
    let assets_path = PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
    let directory = std::env::temp_dir().join(format!("flux-death-effects-{}-{}", crate::runtime::process_id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    let overlay = directory.join("assets");
    std::fs::create_dir_all(&overlay).unwrap();
    std::fs::write(overlay.join("_metadata"), r#"{"name":"death-regression-fixture","priority":999}"#).unwrap();
    std::fs::write(overlay.join("deathfixture.stagehand"), r#"{"type":"deathfixture","scripts":[],"keepAlive":true}"#).unwrap();
    std::fs::write(overlay.join("deathfixture.lua"), r#"
        function update(dt) end
        function shouldDie() return true end
        function die()
          world.setProperty('deathCallback', true)
          world.spawnStagehand(mcontroller.position(), 'deathfixture')
        end
        function uninit() world.setProperty('deathUninit', true) end
    "#).unwrap();
    let assets = Arc::new(AssetDatabase::discover(&[assets_path, overlay], AssetDatabaseOptions::default()).unwrap());
    assert!(assets.asset_exists("/deathfixture.lua"));
    let root = Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
    let contract = LuaApiContract::resolve(LuaApiDialect::Vanilla);
    let mut lua = WorldGameplayLuaFactory::new(root.clone(), contract, LuaBackend::RustLua).create_for_world("death-effects").unwrap();
    let geometry = WorldGeometry::new(64,64);
    let repository = Arc::new(RustWorldRepository::new(directory.join("worlds")).unwrap());
    let metadata = RustWorldMetadata::new("InstanceWorld:death-effects:-:-", geometry).unwrap();
    repository.create_world(&metadata).unwrap();
    let mut world = RustWorldRuntime::persistent(metadata, repository, Some(root), 8).unwrap();
    let handle = world.spawn_monster("poptop", 1, Vec2::new(12.0,12.0)).unwrap();
    {
        let entity = world.server_entities.entity_mut(handle.id).unwrap();
        entity.script = Some(EntityScriptSpec { context: ScriptContextKind::Monster, scripts: Arc::from(["/deathfixture.lua".to_owned()]), config: Arc::new(json!({})), parameters: Arc::new(json!({})), initial_update_delta: 1 });
        entity.status.primary_script_sources = Arc::from([]);
        let creature = entity.creature.as_mut().unwrap();
        creature.combat.knockout_time = 0.0;
        creature.drop_pool = Value::Null;
    }
    world.server_entities.set_client_interest(crate::entity::ClientEntityInterest { connection_id: 1, center: Vec2::new(12.0,12.0), radius: 32.0, window: None, player_entity_id: None }).unwrap();
    world.advance_with_gameplay_lua(1, Some(&mut lua)).unwrap();
    assert!(world.server_entities.entity(handle.id).is_none(), "final creature removed in its death tick");
    assert_eq!(world.kernel.property("deathCallback"), Some(&json!(true)));
    assert_eq!(world.kernel.property("deathUninit"), Some(&json!(true)));
    assert_eq!(world.server_entities.entities().filter(|e| e.class == crate::entity::ServerEntityClass::Stagehand && e.archetype.as_ref() == "deathfixture").count(), 1, "death spawn published without waiting for another creature tick");
    assert!(lua.take_scripted_spawns().is_empty(), "no death spawns left stranded");
    assert!(lua.take_property_writes().is_empty(), "no uninit writes left stranded");
    drop(world); drop(lua);
    std::fs::remove_dir_all(directory).unwrap();
}

/// P1-13: stock `nutmidge` deathActions spawn `kingnutmidgeling` and two
/// `nutmidgeling` (action-spawnmonster, replacement = true). All three must
/// spawn once and stay alive like in Vanilla.
#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn nutmidge_death_spawns_three_living_children() {
    let _ = tracing_subscriber::fmt().with_max_level(tracing::Level::WARN).try_init();
    let assets_path = PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
    let directory = std::env::temp_dir().join(format!("flux-nutmidge-{}-{}", crate::runtime::process_id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(&directory).unwrap();
    let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
    let root = Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
    let contract = LuaApiContract::resolve(LuaApiDialect::Vanilla);
    let mut lua = WorldGameplayLuaFactory::new(root.clone(), contract, LuaBackend::RustLua).create_for_world("nutmidge").unwrap();
    let geometry = WorldGeometry::new(64, 64);
    let repository = Arc::new(RustWorldRepository::new(directory.join("worlds")).unwrap());
    let metadata = RustWorldMetadata::new("InstanceWorld:nutmidge:-:-", geometry).unwrap();
    repository.create_world(&metadata).unwrap();
    let mut world = RustWorldRuntime::persistent(metadata, repository, Some(root), 8).unwrap();
    world.server_entities.set_client_interest(crate::entity::ClientEntityInterest { connection_id: 1, center: Vec2::new(30.0, 30.0), radius: 48.0, window: None, player_entity_id: None }).unwrap();
    let parent = world.spawn_monster("nutmidge", 1, Vec2::new(30.0, 30.0)).unwrap();
    world.advance_with_gameplay_lua(10, Some(&mut lua)).unwrap();
    let count = |world: &RustWorldRuntime, kind: &str| world.server_entities.entities().filter(|e| e.archetype.as_ref() == kind).count();
    let health = |world: &RustWorldRuntime, kind: &str| world.server_entities.entities().filter(|e| e.archetype.as_ref() == kind)
        .map(|e| e.status.stats.resource("health")).collect::<Vec<_>>();
    assert_eq!(count(&world, "nutmidge"), 1, "parent alive before the kill");
    world.server_entities.entity_mut(parent.id).unwrap().status.stats.set_resource("health", 0.0).unwrap();
    // Monster knockout (knockoutTime) precedes shouldDie/die.
    let mut ticks = 0;
    while world.server_entities.entity(parent.id).is_some() && ticks < 600 {
        world.advance_with_gameplay_lua(1, Some(&mut lua)).unwrap();
        ticks += 1;
    }
    eprintln!("parent removed after {ticks} ticks");
    assert!(world.server_entities.entity(parent.id).is_none(), "parent died");
    let spawned = (count(&world, "kingnutmidgeling"), count(&world, "nutmidgeling"));
    eprintln!("after death: king={:?} lings={:?}", health(&world, "kingnutmidgeling"), health(&world, "nutmidgeling"));
    assert_eq!(spawned, (1, 2), "Vanilla deathActions spawn one king and two nutmidgelings");
    world.advance_with_gameplay_lua(120, Some(&mut lua)).unwrap();
    eprintln!("after 2s: king={:?} lings={:?}", health(&world, "kingnutmidgeling"), health(&world, "nutmidgeling"));
    assert_eq!((count(&world, "kingnutmidgeling"), count(&world, "nutmidgeling")), (1, 2), "children stay alive");
    drop(world); drop(lua);
    let _ = std::fs::remove_dir_all(directory);
}
