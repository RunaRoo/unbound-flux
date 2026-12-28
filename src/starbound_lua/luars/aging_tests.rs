use super::*;
use crate::root::RustRoot;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn root_with_overlay(assets: &Path, directory: &Path, marker: &str) -> Arc<RustRoot> {
    fs::create_dir_all(directory.join("alpha53")).unwrap();
    fs::write(
        directory.join("_metadata"),
        r#"{"name":"alpha53-aging-fixture","priority":100}"#,
    )
    .unwrap();
    fs::write(
        directory.join("alpha53/marker.config"),
        serde_json::to_vec(&json!({"value":marker})).unwrap(),
    )
    .unwrap();
    fs::write(
        directory.join("alpha53/module.lua"),
        format!("moduleLoads = (moduleLoads or 0) + 1; moduleValue = '{marker}'"),
    )
    .unwrap();
    let assets = Arc::new(
        crate::assets::AssetDatabase::discover(
            &[assets.to_owned(), directory.to_owned()],
            Default::default(),
        )
        .unwrap(),
    );
    Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap())
}

fn age(root: &RustRoot, source: &str) -> Result<Option<JsonValue>> {
    execute_item_aging(
        root.items(),
        &[("/alpha53/age.lua".into(), Arc::from(source))],
        &json!({"name":"milk","count":1,"parameters":{}}),
        1.0,
    )
}

#[test]
#[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
fn aging_calls_isolate_globals_modules_sources_and_hosts_and_run_vanilla_lifecycle() {
    let assets_path =
        PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "flux-aging-contexts-{}-{nonce}",
        crate::runtime::process_id()
    ));
    let root_a = root_with_overlay(&assets_path, &directory.join("root-a"), "A");
    let source = r#"
        counter = (counter or 0) + 1
        require '/alpha53/module.lua'
        function ageItem(item, aging)
          item.parameters.contextCounter = counter
          item.parameters.moduleCounter = moduleLoads
          item.parameters.moduleValue = moduleValue
          item.parameters.rootValue = root.assetJson('/alpha53/marker.config:value')
          item.parameters.contaminated = math.alpha53Leak ~= nil or root.alpha53Leak ~= nil
          math.alpha53Leak, root.alpha53Leak = true, true
          item.parameters.source = 'first'
          return item
        end
    "#;
    for _ in 0..2 {
        let result = age(&root_a, source).unwrap().unwrap();
        assert_eq!(
            result["parameters"]["contextCounter"], 1,
            "every item starts with fresh script globals"
        );
        assert_eq!(
            result["parameters"]["moduleCounter"], 1,
            "required modules execute in each fresh context"
        );
        assert_eq!(
            result["parameters"]["contaminated"], false,
            "standard/root tables are isolated"
        );
        assert_eq!(result["parameters"]["moduleValue"], "A");
        assert_eq!(result["parameters"]["rootValue"], "A");
    }
    let changed = source.replace("'first'", "'second'");
    assert_eq!(
        age(&root_a, &changed).unwrap().unwrap()["parameters"]["source"],
        "second",
        "a matching script path must not suppress current source bytes"
    );
    let root_b = root_with_overlay(&assets_path, &directory.join("root-b"), "B");
    // The Vanilla compatibility digest hashes paths and sizes, not contents.
    // Equal-length A/B assets deliberately share it; cache ownership must
    // therefore remain per immutable ItemDatabase rather than digest alone.
    assert_eq!(root_a.assets().digest(), root_b.assets().digest());
    assert!(!Arc::ptr_eq(
        root_a.items().lua_module_cache(),
        root_b.items().lua_module_cache()
    ));
    let result = age(&root_b, source).unwrap().unwrap();
    assert_eq!(
        result["parameters"]["rootValue"], "B",
        "callbacks bind the current ItemDatabase host"
    );
    assert_eq!(
        result["parameters"]["moduleValue"], "B",
        "module source caches belong to their immutable root"
    );

    let lifecycle = r#"
        function init() initialized = true end
        function ageItem(item, aging)
          assert(initialized, 'init must run before aging')
          item.parameters.lifecycle = 'aged'
          returnedItem = item
          return item
        end
        function uninit()
          returnedItem.parameters.lifecycle = 'changed-after-return'
          error('expected fixture shutdown error')
        end
    "#;
    assert_eq!(
        age(&root_a, lifecycle).unwrap().unwrap()["parameters"]["lifecycle"],
        "aged",
        "result conversion precedes uninit; shutdown errors do not discard the result"
    );
    assert!(
        age(
            &root_a,
            "function ageItem() math.alpha53Leak = true; error('expected fixture age error') end"
        )
        .is_err()
    );
    assert_eq!(
        age(&root_a, source).unwrap().unwrap()["parameters"]["contaminated"],
        false,
        "a failed context cannot poison the next item"
    );
    assert!(
        age(&root_a, "function ageItem() return nil end")
            .unwrap()
            .is_none()
    );

    let mut food = Some(
        root_a
            .items()
            .create(
                &crate::root::ItemDescriptor::new("milk", 1, json!({"timeToRot":20.0})).unwrap(),
            )
            .unwrap(),
    );
    assert!(root_a.items().age_item(&mut food, 5.0).unwrap());
    assert_eq!(
        food.as_ref().unwrap().descriptor().to_json()["parameters"]["timeToRot"],
        15.0
    );
    assert!(root_a.items().age_item(&mut food, 15.0).unwrap());
    assert_eq!(
        food.unwrap().descriptor().name(),
        "rottenfood",
        "actual vanilla rotting.lua still transforms food"
    );
}

/// Item builders and creatures make a script context each: a dropped one has
/// to give its memory back.
#[test]
fn a_dropped_script_context_frees_its_memory() {
    use luars::{Lua, SafeOption, Stdlib};
    let script = "local t = {} for i = 1, 50 do t[i] = {name = 'x' .. i, f = function() return t end} end \
        setmetatable(t, {__gc = function() end, __index = function(_, k) return k end}) kept = t";
    // Other tests allocate meanwhile; the quietest round counts.
    let kept_per_context = (0..8).map(|_| {
        let before = crate::diagnostics::heap::live_bytes() as isize;
        for _ in 0..100 {
            let mut lua = Lua::new(SafeOption::default());
            lua.open_stdlib(Stdlib::All).unwrap();
            lua.load(script).exec().unwrap();
        }
        (crate::diagnostics::heap::live_bytes() as isize - before) / 100
    }).min().unwrap();
    assert!(kept_per_context < 512, "{kept_per_context} bytes stay behind per context");
}
