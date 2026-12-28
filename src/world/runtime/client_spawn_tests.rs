//! Client SpawnEntity (Monster, Npc, Stagehand): the decoder reads the
//! wire Flux itself sends for the same entity types.
use super::*;
use crate::assets::{AssetDatabase, AssetDatabaseOptions};
use crate::entity::client_spawn::{self, ClientSpawn};
use serde_json::json;

fn world(name: &str) -> (RustWorldRuntime, Arc<RustRoot>, PathBuf) {
    let assets_path = PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
    let directory = std::env::temp_dir().join(format!("flux-{name}-{}-{}", crate::runtime::process_id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(&directory).unwrap();
    let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
    let root = Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
    let repository = Arc::new(RustWorldRepository::new(directory.join("worlds")).unwrap());
    let metadata = RustWorldMetadata::new(&format!("InstanceWorld:{name}:-:-"), WorldGeometry::new(64, 64)).unwrap();
    repository.create_world(&metadata).unwrap();
    (RustWorldRuntime::persistent(metadata, repository, Some(root.clone()), 8).unwrap(), root, directory)
}

fn wire(world: &RustWorldRuntime, root: &RustRoot, handle: crate::entity::model::EntityHandle) -> (Vec<u8>, Vec<u8>) {
    let entity = world.server_entities.entity(handle.id).unwrap();
    let create = crate::entity::wire::build_server_wire_entity(entity, root).unwrap().create;
    (create.store_data.to_vec(), create.first_net_state.to_vec())
}

#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn client_spawned_monster_npc_and_stagehand_round_trip() {
    let (mut world, root, directory) = world("client-spawn");
    let count = |w: &RustWorldRuntime| w.server_entities.entities().count();

    let monster = world.spawn_monster("poptop", 77, Vec2::new(20.5, 30.25)).unwrap();
    let (store, state) = wire(&world, &root, monster);
    let decoded = client_spawn::decode_monster(&store, &state,
        |kind, seed, unique| crate::entity::creature::monster_animator_config(&root, kind, seed, unique)).unwrap();
    let ClientSpawn::Monster { ref type_name, seed, ref position, .. } = decoded else { panic!("not a Monster") };
    assert_eq!((type_name.as_str(), seed), ("poptop", 77));
    assert!((position.x - 20.5).abs() < 0.02 && (position.y - 30.25).abs() < 0.02, "{position:?}");
    let before = count(&world);
    world.spawn_client_entity(decoded).unwrap();
    assert_eq!(count(&world), before + 1);

    let npc = world.spawn_npc_with_parameters("villager", 5, Vec2::new(10.0, 12.0),
        json!({"species": "human", "typeName": "villager", "level": 2.0, "seed": 5, "parameters": {}})).unwrap();
    let (store, state) = wire(&world, &root, npc);
    let decoded = client_spawn::decode_npc(&store, &state).unwrap();
    let ClientSpawn::Npc { ref type_name, seed, ref parameters, ref position } = decoded else { panic!("not an Npc") };
    assert_eq!((type_name.as_str(), seed), ("villager", 5));
    assert_eq!(parameters["species"], "human");
    assert!(parameters["parameters"]["identity"]["name"].is_string());
    assert!((position.x - 10.0).abs() < 0.02 && (position.y - 12.0).abs() < 0.02, "{position:?}");
    let original_name = world.server_entities.entity(npc.id).unwrap().creature.as_ref().unwrap()
        .npc.as_ref().unwrap().identity["name"].clone();
    let before = count(&world);
    world.spawn_client_entity(decoded).unwrap();
    assert_eq!(count(&world), before + 1);
    let copy = world.server_entities.entities().filter(|e| e.class == crate::entity::ServerEntityClass::Npc)
        .map(|e| e.creature.as_ref().unwrap().npc.as_ref().unwrap().identity["name"].clone()).collect::<Vec<_>>();
    assert!(copy.iter().filter(|n| **n == original_name).count() == 2, "identity kept: {copy:?}");

    let config = json!({"type": "clientfixture", "scripts": []});
    let mut store = crate::network::protocol::data_stream::DataWriter::new();
    store.write_json(&config).unwrap();
    let mut state = crate::network::protocol::data_stream::DataWriter::new();
    state.write_bool(true); state.write_f32(3.0); state.write_f32(4.0);
    let decoded = client_spawn::decode_stagehand(&store.into_inner(), &state.into_inner()).unwrap();
    assert_eq!(decoded.position(), Vec2::new(3.0, 4.0));
    world.spawn_client_entity(decoded).unwrap();

    drop(world);
    let _ = std::fs::remove_dir_all(directory);
}

/// TeleporterObject and PhysicsObject (boss doors, elevators, flags) are
/// admitted; physics NetElements follow the animator in Vanilla order.
#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn teleporter_and_physics_objects_generate() {
    let assets_path = PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
    let directory = std::env::temp_dir().join(format!("flux-physics-objects-{}-{}", crate::runtime::process_id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(&directory).unwrap();
    let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
    let root = Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
    let objects = crate::item::ObjectService::new(root.object_database().clone(), root.treasure().clone(),
        root.gameplay().clone(), root.assets().clone(), directory.join("Objects.json")).unwrap();
    for (name, x) in [("bossdoor", 10), ("woodenelevatorshort", 30), ("jumppad", 50), ("flaghuman", 70)] {
        let resolved = root.object_database().resolve_config(name, json!({})).unwrap();
        let id = objects.create_generated_object(&resolved, [x, 10], 1, 0)
            .unwrap_or_else(|e| panic!("{name}: {e:#}"));
        let state = objects.get(id).unwrap();
        match crate::item::object::PhysicsObjectNet::from_config(&resolved.config, &resolved.parameters).unwrap() {
            Some(physics) => {
                assert!(!physics.forces.is_empty() || !physics.collisions.is_empty(), "{name} has physics entries");
                let mut w = crate::network::protocol::data_stream::DataWriter::new();
                physics.write(&mut w);
                let tail = w.into_inner();
                assert!(state.wire_first_net_state.ends_with(&tail), "{name} wire ends with physics elements");
            }
            None => {
                assert_eq!(name, "flaghuman");
                assert!(state.unique_id.as_deref().is_some_and(|u| u.len() == 32), "teleporter gets a Uuid hex uniqueId");
            }
        }
    }
    drop(objects);
    let _ = std::fs::remove_dir_all(directory);
}

/// A client-mastered vehicle's slave reads the net state the server's own
/// Vehicle writes, full and delta (P6-06). The boat has two lounge
/// positions and a moving collision, so every part of the layout is used.
#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn client_vehicle_slave_reads_vehicle_net_state() {
    use crate::combat::{EntityDamageTeam, TeamType};
    use crate::entity::client_wire::ClientVehicle;
    use crate::entity::vehicle::VehicleState;
    let (_world, root, directory) = world("client-vehicle");
    let mut master = VehicleState::create(&root, "boat", json!({})).unwrap();
    master.mc.position = [40.5, 20.25];
    let mut slave = ClientVehicle::new(&master.net_store().unwrap(), &root).unwrap();
    let first = master.net_state().unwrap();
    slave.apply(&first.full()).unwrap();
    assert!(slave.valid());
    assert!((slave.movement.position.x - 40.5).abs() < 0.02 && (slave.movement.position.y - 20.25).abs() < 0.02);
    assert_eq!(slave.state.moving_collisions().iter().flatten().count(), 1, "deck starts enabled");

    master.damage_team = EntityDamageTeam { team_type: TeamType::Friendly, team: 3 };
    master.callback("setMovingCollisionEnabled", &[json!("deck"), json!(false)]).unwrap();
    master.callback("setLoungeEnabled", &[json!("titanicPose"), json!(false)]).unwrap();
    master.callback("setLoungeEmote", &[json!("drivingSeat"), json!("happy")]).unwrap();
    master.mc.position = [41.0, 20.25];
    let second = master.net_state().unwrap();
    slave.apply(&second.top_delta(&first).unwrap()).unwrap();
    assert_eq!(slave.state.damage_team, master.damage_team);
    assert!(!slave.state.lounges["titanicPose"].enabled);
    assert_eq!(slave.state.lounges["drivingSeat"].emote.as_deref(), Some("happy"));
    assert_eq!(slave.state.moving_collisions().iter().flatten().count(), 0);
    let hit = slave.combatant(-65_537, 1).unwrap();
    assert!(hit.hittable && hit.hit_poly.is_some());
    assert!((hit.position.x - 41.0).abs() < 0.02);
    let _ = std::fs::remove_dir_all(directory);
}
