use super::*;
use crate::{assets::{AssetDatabase, AssetDatabaseOptions}, gameplay_lua::WorldGameplayLuaFactory, scripting::backend::LuaBackend, starbound_lua::dialect::{LuaApiContract, LuaApiDialect}};
use serde_json::{json, Value as JsonValue};

fn pets(world: &RustWorldRuntime) -> Vec<(i32, Option<String>, JsonValue)> {
    world.server_entities.entities()
        .filter(|entity| entity.archetype.as_ref() == "poptop")
        .map(|entity| (entity.handle.id.0, entity.unique_id.clone(), entity.parameters.as_ref().clone()))
        .collect()
}

/// Vanilla `ContainerObject` is an `Object`: the stock pet tether's
/// `pettether.lua` must run, release the pod's pet with the tether's unique
/// id, keep it (the pet recalls itself when `loadUniqueEntity(tether)`
/// fails), exchange status by unique id, and recall it when the pod leaves.
#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn stock_pet_tether_releases_tracks_persists_and_recalls_its_pet() {
    let _ = tracing_subscriber::fmt().with_max_level(tracing::Level::WARN).try_init();
    let assets_path = PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
    let directory = std::env::temp_dir().join(format!("flux-pet-tether-{}-{}", crate::runtime::process_id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(&directory).unwrap();
    let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
    let root = Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
    let inventories = Arc::new(crate::item::PlayerInventoryService::compile(
        root.assets(), root.items().clone(), directory.join("players")).unwrap());
    let container_path = directory.join("Containers.json");
    let containers = Arc::new(crate::item::ContainerService::new(
        root.items().clone(), root.treasure().clone(), inventories.clone(), &container_path).unwrap());
    let objects = Arc::new(crate::item::ObjectService::new(
        root.object_database().clone(), root.treasure().clone(), root.gameplay().clone(), root.assets().clone(),
        directory.join("Objects.json")).unwrap());

    let contract = LuaApiContract::resolve(LuaApiDialect::Vanilla);
    let mut lua = WorldGameplayLuaFactory::new(root.clone(), contract, LuaBackend::RustLua).create_for_world("pet-tether").unwrap();
    let geometry = WorldGeometry::new(64, 64);
    let repository = Arc::new(RustWorldRepository::new(directory.join("worlds")).unwrap());
    let metadata = RustWorldMetadata::new("InstanceWorld:pet-tether:-:-", geometry).unwrap();
    repository.create_world(&metadata).unwrap();
    let mut world = RustWorldRuntime::persistent_with_engine(
        metadata, repository, Some(root.clone()), None, Some(containers.clone()), Some(objects),
        crate::config::EngineConfig::default(), 8,
    ).unwrap();

    let resolved = root.object_database().resolve_config("pettether", json!({})).unwrap();
    let orientations = crate::item::object::compile_object_placement_orientations(
        &resolved, root.gameplay().as_ref(), root.assets().as_ref()).unwrap();
    let container_id = containers.create_generated_object(&resolved, [20, 20], 1, &orientations[1], 1.0, 1)
        .unwrap().container.id;
    let tether_entity = world.spawn_container_object(container_id).unwrap();
    world.server_entities.set_client_interest(crate::entity::ClientEntityInterest {
        connection_id: 1, center: Vec2::new(20.0, 20.0), radius: 48.0, window: None, player_entity_id: None,
    }).unwrap();

    containers.put_items_json(container_id, &[json!({"name":"filledcapturepod","count":1,"parameters":{
        "podUuid":"0123456789abcdef0123456789abcdef",
        "pets":[{"name":"Testy","config":{"type":"poptop","parameters":{}}}]
    }})]).unwrap();

    let mut step = |world: &mut RustWorldRuntime, lua: &mut crate::gameplay_lua::WorldGameplayLuaRuntime, ticks: u32| {
        for _ in 0..ticks { world.advance_with_gameplay_lua(1, Some(lua)).unwrap(); }
    };
    step(&mut world, &mut lua, 20);

    assert!(world.is_scripted_object_entity(tether_entity), "the stock pet tether runs pettether.lua");
    let tether_unique = containers.script_source(container_id).unwrap().unique_id
        .expect("pettether finishInit sets and persists the tether uniqueId");
    assert_eq!(containers.container_for_unique_id(&tether_unique), Some(container_id));
    let released = pets(&world);
    assert_eq!(released.len(), 1, "the pod's pet is released once: {released:?}");
    let (pet_entity, _, parameters) = &released[0];
    assert_eq!(parameters["tetherUniqueId"], json!(tether_unique.as_ref()));
    assert_eq!(parameters["podUuid"], "0123456789abcdef0123456789abcdef");
    let pet_unique = parameters["uniqueId"].as_str().expect("Pet:spawn assigns the pet uniqueId").to_owned();

    // capturable.update recalls a pet whose tether loadUniqueEntity fails, and
    // the tether's status request reaches the pet by unique id.
    step(&mut world, &mut lua, 240);
    let tracked = pets(&world);
    assert_eq!(tracked.len(), 1, "the pet stays while its tether resolves: {tracked:?}");
    assert_eq!(tracked[0].0, *pet_entity);
    assert_eq!(tracked[0].1.as_deref(), Some(pet_unique.as_str()), "capturable.update applies the configured uniqueId");
    let pod = containers.snapshot(container_id).unwrap().slots[0].clone();
    assert!(pod["parameters"]["currentPets"].is_array(),
        "pet.status replies update the pod item through updateItemsFromPods: {pod}");
    assert_eq!(pod["parameters"]["podItemHasPriority"], true);

    // Script state persists with the container.
    containers.flush().unwrap();
    let reloaded = crate::item::ContainerService::new(
        root.items().clone(), root.treasure().clone(), inventories, &container_path).unwrap();
    assert_eq!(reloaded.script_source(container_id).unwrap().unique_id.as_deref(), Some(tether_unique.as_ref()));
    drop(reloaded);

    // Taking the pod out recalls the pet (pet.returnToPod -> despawn).
    containers.take_all(container_id).unwrap();
    step(&mut world, &mut lua, 300);
    assert!(pets(&world).is_empty(), "the recalled pet leaves the World: {:?}", pets(&world));

    drop(world); drop(lua);
    let _ = std::fs::remove_dir_all(directory);
}
