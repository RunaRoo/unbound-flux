use super::*;
use std::fs;
use crate::entity::physics::{CollisionKind, RectF, V2};

struct EmptyWorld;
impl PhysicsWorld for EmptyWorld {
    fn geometry(&self) -> WorldGeometry { WorldGeometry::new(128,128) }
    fn gravity(&mut self, _: V2) -> Result<f32> { Ok(0.0) }
    fn tile_collision(&mut self, _: i32, _: i32) -> Result<CollisionKind> { Ok(CollisionKind::None) }
    fn liquid_level(&mut self, _: &RectF) -> Result<(u8,f32)> { Ok((0,0.0)) }
    fn liquid_level_at(&mut self, _: [i32;2]) -> Result<(u8,f32)> { Ok((0,0.0)) }
}

/// Uses stock food aging Lua, real ItemDrop services and actual disk reloads.
#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn ground_drop_reload_preserves_food_and_epoch_ages_but_resets_transient_motion() {
    let path = PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
    let assets = Arc::new(crate::assets::AssetDatabase::discover(&[path], Default::default()).unwrap());
    let root = crate::root::RustRoot::build(assets.clone(), &crate::config::LuaConfig::default()).unwrap();
    assert!(root.items().contains("alienmeat"), "fixture requires the stock Raw Steak item");
    assert!(root.items().contains("rottenfood"));
    let directory = std::env::temp_dir().join(format!("flux-drop-reload-{}-{}",crate::runtime::process_id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    let inventories = Arc::new(PlayerInventoryService::compile(&assets, root.items().clone(), directory.join("players")).unwrap());
    let store = directory.join("ItemDrops.json");
    let open = || ItemDropService::new(&assets, root.items().clone(), inventories.clone(), &store).unwrap();
    let drops = open();
    let food = ItemDescriptor::new("alienmeat",1,serde_json::json!({"timeToRot":30.0,"fixtureTag":"retained"})).unwrap();
    let spawned = drops.spawn(&food,[40.0,60.0],[8.0,0.0],false,5.0).unwrap();
    let short_lived = ItemDescriptor::new("dirtmaterial",3,serde_json::json!({"timeToLive":10.0})).unwrap();
    let expiring = drops.spawn(&short_lived,[80.0,60.0],[0.0,0.0],false,0.0).unwrap();
    let mut world = EmptyWorld;
    drops.tick(1.0/60.0,Some(100.0),&mut world, |_|None).unwrap();
    drops.tick(1.0/60.0,Some(104.0),&mut world, |_|None).unwrap();
    let before = drops.get(spawned.id).unwrap();
    assert_eq!(before.age_seconds,4.0);
    assert!(before.velocity[0] != 0.0 && before.intangible_remaining > 0.0);
    let taken = drops.spawn(&short_lived,[100.0,60.0],[0.0,0.0],false,0.0).unwrap();
    assert!(drops.script_take(taken.id,Some(-65536)).unwrap().is_some());
    drops.flush().unwrap(); drop(drops);
    let drops = open();
    assert!(drops.get(taken.id).is_none(), "a completed scripted take is not resurrected by disk reload");
    let restored = drops.get(spawned.id).unwrap();
    assert_eq!(restored.item,before.item);
    assert_eq!(restored.position,before.position);
    assert_eq!(restored.age_seconds,4.0);
    assert_eq!(restored.last_epoch_time,Some(104.0));
    assert_eq!(restored.age_items_elapsed,4.0);
    assert_eq!(restored.velocity,[0.0,0.0],"Vanilla diskStore excludes velocity");
    assert_eq!(restored.intangible_remaining,0.0,"Vanilla disk constructor leaves its GameTimer done");
    drops.tick(1.0/60.0,Some(120.0),&mut world, |_|None).unwrap();
    let aged = drops.get(spawned.id).unwrap();
    assert_eq!(aged.mode,ItemDropMode::Available);
    assert_eq!(aged.item.name(),"alienmeat");
    assert_eq!(aged.item.count(),1);
    assert_eq!(aged.item.parameters["timeToRot"],serde_json::json!(10.0));
    assert_eq!(aged.item.parameters["fixtureTag"],serde_json::json!("retained"));
    assert!(drops.get(expiring.id).is_none(),"unloaded world time must expire ground loot");
    drops.flush().unwrap(); drop(drops);
    let drops = open();
    drops.tick(1.0/60.0,Some(140.0),&mut world, |_|None).unwrap();
    let rotten = drops.get(spawned.id).unwrap();
    assert_eq!(rotten.item.name(),"rottenfood");
    assert_eq!(rotten.item.count(),1,"aging transforms the full saved stack without loss");
    drops.flush().unwrap(); drop(drops);
    let drops = open();
    assert_eq!(drops.list().len(),1,"expired drop stays gone after a second restart");
    assert_eq!(drops.get(spawned.id).unwrap().item.name(),"rottenfood");
    drop(drops); fs::remove_dir_all(directory).unwrap();
}
