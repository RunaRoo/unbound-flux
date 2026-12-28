use super::*;
use std::fs;
use serde_json::json;

fn milk() -> JsonValue {
    json!({"name":"milk","count":1,"parameters":{"timeToRot":100.0}})
}

fn time_to_rot(service: &ContainerService, id: u64) -> f64 {
    let state = service.snapshot(id).unwrap();
    assert_eq!(state.slots[0]["name"], "milk");
    state.slots[0]["parameters"]["timeToRot"].as_f64().unwrap()
}

fn create(
    service: &ContainerService,
    root: &crate::root::RustRoot,
    object: &str,
    parameters: JsonValue,
    position: [i32; 2],
) -> u64 {
    let resolved = root
        .object_database()
        .resolve_config(object, parameters)
        .unwrap();
    let orientations = crate::item::object::compile_object_placement_orientations(
        &resolved,
        root.gameplay().as_ref(),
        root.assets().as_ref(),
    )
    .unwrap();
    service
        .create_generated_object(&resolved, position, 0, &orientations[0], 1.0, 1)
        .unwrap()
        .container
        .id
}

#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn stock_container_aging_preserves_empty_cadence_instance_overrides_and_reload() {
    let assets_path =
        PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
    let assets = Arc::new(
        crate::assets::AssetDatabase::discover(&[assets_path], Default::default()).unwrap(),
    );
    let root = Arc::new(
        crate::root::RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap(),
    );
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "flux-container-aging-{}-{nonce}",
        crate::runtime::process_id()
    ));
    fs::create_dir_all(&directory).unwrap();
    let inventories = Arc::new(
        PlayerInventoryService::compile(
            root.assets(),
            root.items().clone(),
            directory.join("players"),
        )
        .unwrap(),
    );
    let path = directory.join("Containers.json");
    let service = ContainerService::new(
        root.items().clone(),
        root.treasure().clone(),
        inventories.clone(),
        &path,
    )
    .unwrap();
    let chest = create(&service, &root, "woodenchest", json!({}), [0, 0]);
    let fridge = create(
        &service,
        &root,
        "fridge",
        json!({"initialItems":[milk()]}),
        [4, 0],
    );
    let warm_fridge = create(
        &service,
        &root,
        "fridge",
        json!({"itemAgeMultiplier":1.0,"initialItems":[milk()]}),
        [8, 0],
    );
    let fast_fridge = create(
        &service,
        &root,
        "fridge",
        json!({"itemAgeMultiplier":2.0,"ageItemsEvery":5.0,"initialItems":[milk()]}),
        [12, 0],
    );
    let mut cache = BTreeMap::new();
    let tick =
        |service: &ContainerService, epoch: f64, cache: &mut BTreeMap<String, (f64, f64)>| {
            service
                .tick(1.0 / 60.0, epoch, &mut |object, parameters| {
                    cached_age_config(&root, cache, object, parameters)
                })
                .unwrap();
        };
    tick(&service, 0.0, &mut cache);
    tick(&service, 9.0, &mut cache);
    assert_eq!(
        service.inner.lock().unwrap().containers[&chest]
            .age_items_timer
            .elapsed_time,
        9.0,
        "an empty chest retains the same timer cadence as vanilla"
    );
    service.put_items_json(chest, &[milk()]).unwrap();
    tick(&service, 10.0, &mut cache);
    assert_eq!(
        time_to_rot(&service, chest),
        100.0,
        "ageItemsEvery uses >, not >="
    );
    assert_eq!(time_to_rot(&service, warm_fridge), 100.0);
    assert_eq!(time_to_rot(&service, fast_fridge), 82.0);
    tick(&service, 11.0, &mut cache);
    assert_eq!(
        time_to_rot(&service, chest),
        89.0,
        "new food uses the existing container cadence"
    );
    assert_eq!(
        time_to_rot(&service, fridge),
        100.0,
        "stock fridge multiplier0 preserves food"
    );
    assert_eq!(
        time_to_rot(&service, warm_fridge),
        89.0,
        "same named object honors its instance override"
    );
    tick(&service, 14.0, &mut cache);
    service.flush().unwrap();
    drop(service);
    // Migrate a pre-alpha52 file: parameters are recoverable from Object netStore.
    let mut store: JsonValue = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for state in store["containers"].as_array_mut().unwrap() {
        state.as_object_mut().unwrap().remove("parameters");
    }
    fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
    let service = ContainerService::new(
        root.items().clone(),
        root.treasure().clone(),
        inventories,
        &path,
    )
    .unwrap();
    assert_eq!(
        service.inner.lock().unwrap().containers[&warm_fridge].parameters["itemAgeMultiplier"],
        1.0
    );
    tick(&service, 20.0, &mut cache);
    tick(&service, 21.0, &mut cache);
    assert_eq!(
        time_to_rot(&service, chest),
        89.0,
        "persisted residual reaches exactly10 without aging"
    );
    tick(&service, 22.0, &mut cache);
    assert_eq!(
        time_to_rot(&service, chest),
        78.0,
        "unloaded epoch time counts on resume"
    );
    assert_eq!(
        time_to_rot(&service, warm_fridge),
        78.0,
        "instance multiplier survives legacy migration"
    );
    assert_eq!(time_to_rot(&service, fridge), 100.0);
    assert!(
        cached_age_config(
            &root,
            &mut cache,
            "fridge",
            &json!({"itemAgeMultiplier":null})
        )
        .is_err(),
        "invalid overrides must not reuse a cached default entry"
    );
}
