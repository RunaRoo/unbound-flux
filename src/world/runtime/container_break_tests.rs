use super::*;
use crate::{assets::{AssetDatabase, AssetDatabaseOptions}, gameplay_lua::{WorldGameplayLuaFactory, WorldGameplayLuaRuntime}, scripting::backend::LuaBackend, starbound_lua::dialect::{LuaApiContract, LuaApiDialect}};
use crate::world::tile_protocol::{DamageTileGroup, TileDamage, TileDamageType, TileLayer};
use serde_json::json;

struct Fixture {
    directory: PathBuf,
    root: Arc<RustRoot>,
    containers: Arc<crate::item::ContainerService>,
    drops: Arc<crate::item::ItemDropService>,
    world: RustWorldRuntime,
    lua: WorldGameplayLuaRuntime,
}

fn fixture(name: &str) -> Fixture {
    let _ = tracing_subscriber::fmt().with_max_level(tracing::Level::WARN).try_init();
    let assets_path = PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
    let directory = std::env::temp_dir().join(format!("flux-{name}-{}-{}", crate::runtime::process_id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(&directory).unwrap();
    let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
    let root = Arc::new(RustRoot::build(assets.clone(), &crate::config::LuaConfig::default()).unwrap());
    let inventories = Arc::new(crate::item::PlayerInventoryService::compile(
        root.assets(), root.items().clone(), directory.join("players")).unwrap());
    let containers = Arc::new(crate::item::ContainerService::new(
        root.items().clone(), root.treasure().clone(), inventories.clone(), directory.join("Containers.json")).unwrap());
    let objects = Arc::new(crate::item::ObjectService::new(
        root.object_database().clone(), root.treasure().clone(), root.gameplay().clone(), root.assets().clone(),
        directory.join("Objects.json")).unwrap());
    let drops = Arc::new(crate::item::ItemDropService::new(
        &assets, root.items().clone(), inventories, directory.join("ItemDrops.json")).unwrap());
    let contract = LuaApiContract::resolve(LuaApiDialect::Vanilla);
    let lua = WorldGameplayLuaFactory::new(root.clone(), contract, LuaBackend::RustLua).create_for_world(name).unwrap();
    let geometry = WorldGeometry::new(64, 64);
    let repository = Arc::new(RustWorldRepository::new(directory.join("worlds")).unwrap());
    let metadata = RustWorldMetadata::new(&format!("InstanceWorld:{name}:-:-"), geometry).unwrap();
    repository.create_world(&metadata).unwrap();
    let mut world = RustWorldRuntime::persistent_with_engine(
        metadata, repository, Some(root.clone()), Some(drops.clone()), Some(containers.clone()), Some(objects),
        crate::config::EngineConfig::default(), 8,
    ).unwrap();
    world.server_entities.set_client_interest(crate::entity::ClientEntityInterest {
        connection_id: 1, center: Vec2::new(20.0, 20.0), radius: 48.0, window: None, player_entity_id: None,
    }).unwrap();
    Fixture { directory, root, containers, drops, world, lua }
}

impl Fixture {
    fn place(&mut self, object: &str, position: [i32; 2]) -> (u64, i32) {
        let resolved = self.root.object_database().resolve_config(object, json!({})).unwrap();
        let orientations = crate::item::object::compile_object_placement_orientations(
            &resolved, self.root.gameplay().as_ref(), self.root.assets().as_ref()).unwrap();
        let id = self.containers.create_generated_object(&resolved, position, 1, &orientations[0], 1.0, 1)
            .unwrap().container.id;
        (id, self.world.spawn_container_object(id).unwrap())
    }

    /// A container record as client ObjectItem placement creates it, before
    /// any entity exists (the network layer calls spawn_placed_container_object).
    fn container_record(&self, object: &str, position: [i32; 2]) -> u64 {
        let resolved = self.root.object_database().resolve_config(object, json!({})).unwrap();
        let orientations = crate::item::object::compile_object_placement_orientations(
            &resolved, self.root.gameplay().as_ref(), self.root.assets().as_ref()).unwrap();
        self.containers.create_generated_object(&resolved, position, 1, &orientations[0], 1.0, 1)
            .unwrap().container.id
    }

    /// Solid dirt foreground (Block collision) at row `y` for x in `xs`.
    fn floor(&mut self, xs: std::ops::Range<i32>, y: i32) {
        let dirt = self.root.material_id("dirt").expect("stock dirt material");
        for x in xs {
            let p = TilePos::new(x, y);
            let sector_position = WorldGeometry::tile_to_sector(p);
            let local = WorldGeometry::tile_offset_in_sector(p);
            let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y))).unwrap();
            let mut tile = self.world.tile_and_liquid(p).unwrap().0;
            tile.foreground_material = dirt;
            tile.collision = 5;
            self.world.set_tile(sector_position, index, tile).unwrap();
        }
    }

    fn step(&mut self, ticks: u32) {
        for _ in 0..ticks { self.world.advance_with_gameplay_lua(1, Some(&mut self.lua)).unwrap(); }
    }

    /// A Beamish (matter manipulator) hit on one tile, as DamageTileGroup.
    fn hit(&mut self, position: [i32; 2], amount: f32) {
        self.world.damage_tiles(DamageTileGroup {
            positions: vec![TilePos::new(position[0], position[1])],
            layer: TileLayer::Foreground,
            source_position: Vec2::new(position[0] as f32, position[1] as f32 + 3.0),
            damage: TileDamage { damage_type: TileDamageType::Beamish, amount, harvest_level: 1 },
            source_entity: None,
        }).unwrap();
    }

    /// Dropped item totals by name.
    fn drop_names(&self) -> Vec<(String, u64)> {
        let mut totals = BTreeMap::<String, u64>::new();
        for state in self.drops.list() { *totals.entry(state.item.name().to_owned()).or_default() += state.item.count(); }
        totals.into_iter().collect()
    }
}

/// Vanilla Object::damageTiles + Object::destroy + ContainerObject::destroy:
/// a struck chest recovers, a broken one drops its object item and all its
/// contents, frees its tiles and leaves the World.
#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn stock_chest_breaks_from_tile_damage_and_drops_contents() {
    let mut f = fixture("container-break");
    let (chest, entity) = f.place("woodenchest", [20, 20]);
    let spaces = f.world.container_tile_entities[&chest].occupied_tiles().collect::<Vec<_>>();
    assert!(spaces.len() > 1, "every chest space is indexed, not only the root: {spaces:?}");
    for space in &spaces { assert_eq!(f.world.container_by_space.get(space), Some(&chest)); }
    f.containers.put_items_json(chest, &[json!({"name":"milk","count":1}), json!({"name":"milk","count":1}), json!({"name":"torch","count":5})]).unwrap();

    // A small hit on a non-root space damages, then recovers.
    let side = *spaces.iter().find(|space| **space != TilePos::new(20, 20)).unwrap();
    f.hit([side.x, side.y], 0.1);
    assert!(f.world.container_handles.contains_key(&chest));
    assert!(f.world.damaged_containers.contains(&chest), "partial damage is tracked for recovery");
    f.step(600);
    assert!(!f.world.damaged_containers.contains(&chest), "EntityTileDamageStatus recovers");

    f.hit([side.x, side.y], 10_000.0);
    assert!(!f.world.container_handles.contains_key(&chest), "the broken chest leaves the World");
    assert!(f.world.server_entities.entity(crate::game::EntityId(entity)).is_none());
    assert!(f.containers.snapshot(chest).is_err(), "its Container record is removed");
    assert!(f.world.container_by_space.is_empty() && f.world.container_by_support.is_empty());
    assert_eq!(f.drop_names(), vec![("milk".into(), 2), ("torch".into(), 5), ("woodenchest".into(), 1)],
        "the object item and every stored stack drop (stock milk stacks to 1)");
    let Fixture { directory, world, lua, .. } = f;
    drop(world); drop(lua);
    let _ = std::fs::remove_dir_all(directory);
}

/// Breaking a stock pet tether runs its uninit (recall every pod), drops the
/// pod and the tether, and the released pet leaves.
#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn breaking_stock_pet_tether_recalls_pet_and_drops_pod() {
    let mut f = fixture("tether-break");
    let (tether, _) = f.place("pettether", [20, 20]);
    f.containers.put_items_json(tether, &[json!({"name":"filledcapturepod","count":1,"parameters":{
        "podUuid":"fedcba9876543210fedcba9876543210",
        "pets":[{"name":"Testy","config":{"type":"poptop","parameters":{}}}]
    }})]).unwrap();
    f.step(30);
    let pets = |world: &RustWorldRuntime| world.server_entities.entities().filter(|e| e.archetype.as_ref() == "poptop").count();
    assert_eq!(pets(&f.world), 1, "pet released before the break");

    f.hit([20, 20], 10_000.0);
    assert!(!f.world.container_handles.contains_key(&tether));
    let names = f.drop_names().into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    assert_eq!(names, vec!["filledcapturepod".to_owned(), "pettether".to_owned()]);
    f.step(300);
    assert_eq!(pets(&f.world), 0, "pettether uninit recalls the pet");
    let Fixture { directory, world, lua, .. } = f;
    drop(world); drop(lua);
    let _ = std::fs::remove_dir_all(directory);
}

/// P1-11: client ObjectItem placement of a stock chest. The placed chest needs
/// free, supported spaces (Object::init + placement checks), like generic
/// Objects; a second chest on the same or an overlapping tile is rejected so
/// the network layer refunds the item instead of stacking invisible chests.
#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn placed_stock_chest_requires_free_supported_spaces() {
    let mut f = fixture("container-place");
    f.floor(10..34, 19);

    let first = f.container_record("woodenchest", [20, 20]);
    let entity = f.world.spawn_placed_container_object(first).expect("chest on a dirt floor is placeable");
    assert!(f.world.entities.entity_exists(entity), "placed chest is a live replicated entity");
    let header = crate::item::ObjectInitialHeader::decode(&f.containers.wire_object(first).unwrap().first_net_state).unwrap();
    assert!(header.orientation_index.is_some(), "replicated chest carries a resolved orientation, never NPos");
    let spaces = f.world.container_tile_entities[&first].occupied_tiles().collect::<Vec<_>>();
    assert!(spaces.len() > 1);

    for (position, why) in [([20, 20], "same root tile"), ([21, 20], "overlapping space"), ([20, 30], "no support below")] {
        let id = f.container_record("woodenchest", position);
        assert!(f.world.spawn_placed_container_object(id).is_err(), "{why} must be rejected");
        assert!(!f.world.container_handles.contains_key(&id), "{why}: no live entity");
        f.containers.remove(id).unwrap();
    }
    for space in &spaces { assert_eq!(f.world.container_by_space.get(space), Some(&first), "first chest keeps its spaces"); }

    // Root such that the new chest's leftmost space is right of the first's rightmost.
    let (min_x, max_x) = (spaces.iter().map(|p| p.x).min().unwrap(), spaces.iter().map(|p| p.x).max().unwrap());
    let beside = f.container_record("woodenchest", [max_x + 1 + (20 - min_x), 20]);
    f.world.spawn_placed_container_object(beside).expect("adjacent free, supported spot is placeable");
    let Fixture { directory, world, lua, .. } = f;
    drop(world); drop(lua);
    let _ = std::fs::remove_dir_all(directory);
}

/// P1-11 repair: a container saved by alpha <= 56 with orientationIndex = NPos
/// is given orientation 0 (the one its TileEntity spaces use) on registration.
#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn container_saved_with_npos_orientation_is_repaired_on_registration() {
    let mut f = fixture("container-npos");
    let id = f.container_record("woodenchest", [20, 20]);
    let mut wire = f.containers.wire_object(id).unwrap().first_net_state;
    let header = crate::item::ObjectInitialHeader::decode(&wire).unwrap();
    assert_eq!(header.orientation_index, Some(0));
    // orientationIndex is a one-byte VLQ (index + 1) just before the trailing elements.
    assert_eq!(wire[header.trailing_offset - 1], 1);
    wire[header.trailing_offset - 1] = 0;
    header.set_interactive(&mut wire, false).unwrap();
    let simulated = crate::item::ObjectInitialHeader::decode(&wire).unwrap();
    assert_eq!((simulated.orientation_index, simulated.interactive), (None, false), "simulated alpha56 client-placed record");
    f.containers.replace_wire_first_net_state(id, wire).unwrap();

    f.world.spawn_container_object(id).unwrap();
    let repaired = crate::item::ObjectInitialHeader::decode(&f.containers.wire_object(id).unwrap().first_net_state).unwrap();
    assert_eq!(repaired.orientation_index, Some(0));
    assert!(repaired.interactive, "ContainerObject::init(Master) sets interactive (P1-12)");
    assert_eq!(repaired.tile_position, [20, 20]);
    let Fixture { directory, world, lua, .. } = f;
    drop(world); drop(lua);
    let _ = std::fs::remove_dir_all(directory);
}

/// P7-03: `ContainerObject::burnContainerContents` burns fuel stacks in slot
/// order up to ship.maxFuel, rounding the last stack up like Vanilla.
#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn fuel_hatch_burns_fuel_up_to_max_like_vanilla() {
    let f = fixture("fuel-burn");
    let hatch = f.container_record("woodenchest", [20, 20]);
    // uraniumrod fuelAmount 25, uraniumore 10.
    let left = f.containers.put_items_json(hatch, &[json!({"name": "uraniumrod", "count": 3}), json!({"name": "uraniumore", "count": 50})]).unwrap();
    assert!(left.is_empty(), "items fit: {left:?}");
    // 0 -> 100: three rods = 75, then ceil(25/10) = 3 ore -> 105 clamped to 100.
    assert_eq!(f.containers.burn_contents(hatch, 0, 100).unwrap(), 100);
    let counts = |c: &crate::item::ContainerService| c.snapshot(hatch).unwrap().slots.to_string();
    let after = counts(&f.containers);
    assert!(!after.contains("uraniumrod"), "every rod burned: {after}");
    assert!(after.contains("47"), "three ore burned (47 left): {after}");
    // Full tank burns nothing; no maxFuel (terrestrial World) burns nothing.
    assert_eq!(f.containers.burn_contents(hatch, 100, 100).unwrap(), 100);
    assert_eq!(f.containers.burn_contents(hatch, 0, 0).unwrap(), 0);
    assert!(counts(&f.containers).contains("47"));
    let _ = std::fs::remove_dir_all(&f.directory);
}

/// A ContainerObject is a WireEntity like any Object: it can be wired, the
/// connections are stored with it (also in the Vanilla record), and they go
/// when the other end is gone.
#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn wired_containers_keep_their_connections() {
    use crate::world::wiring::{nodes_from_vanilla, ConnectWire, WireConnection};
    let mut f = fixture("container-wires");
    f.floor(10..40, 19);
    let mut place = |f: &mut Fixture, position: [i32; 2], nodes: serde_json::Value| {
        let resolved = f.root.object_database().resolve_config("woodenchest", nodes).unwrap();
        let orientations = crate::item::object::compile_object_placement_orientations(
            &resolved, f.root.gameplay().as_ref(), f.root.assets().as_ref()).unwrap();
        let id = f.containers.create_generated_object(&resolved, position, 1, &orientations[0], 1.0, 1).unwrap().container.id;
        f.world.spawn_container_object(id).unwrap();
        id
    };
    let source = place(&mut f, [20, 20], json!({"outputNodes": [[0, 0]]}));
    let target = place(&mut f, [30, 20], json!({"inputNodes": [[0, 0], [1, 0]]}));
    f.step(2);
    let output = WireConnection { entity_location: [20, 20], node_index: 0 };
    let input = WireConnection { entity_location: [30, 20], node_index: 1 };
    f.world.connect_wire(Some(&mut f.lua), ConnectWire { output, input }).unwrap();
    f.step(5);

    // A second service on the same file: what a reloaded World sees.
    f.containers.flush().unwrap();
    let inventories = Arc::new(crate::item::PlayerInventoryService::compile(
        f.root.assets(), f.root.items().clone(), f.directory.join("players")).unwrap());
    let reloaded = crate::item::ContainerService::new(
        f.root.items().clone(), f.root.treasure().clone(), inventories, f.directory.join("Containers.json")).unwrap();
    assert_eq!(reloaded.script_source(source).unwrap().output_wire_nodes[0].connections, vec![input]);
    let stored = reloaded.script_source(target).unwrap().input_wire_nodes;
    assert!(stored[0].connections.is_empty());
    assert_eq!(stored[1].connections, vec![output]);
    let record = reloaded.vanilla_disk_store(target).unwrap();
    assert_eq!(nodes_from_vanilla(record.get("inputWireNodes")), stored);

    f.world.break_container(source, false).unwrap();
    f.step(5);
    assert!(f.containers.script_source(target).unwrap().input_wire_nodes[1].connections.is_empty());
}
