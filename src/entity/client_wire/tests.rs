use super::*;
use crate::{
    combat::{DamageManager, DamageSource, TeamType},
    entity::{animator::Animator, net_state::NetState},
    network::protocol::data_stream::DataWriter,
};

struct Assets;
impl CombatAssets for Assets {
    fn item(&self, d: &ItemDescriptor) -> Result<Option<(ActiveItemState, Vec<Skip>)>> {
        if d.is_null() {
            return Ok(None);
        }
        let mut item = super::super::active_item::tests::sample_item();
        item.name = d.name().to_owned();
        Ok(Some((item, animator_schema(&json!({})))))
    }
    fn arms(&self, _: &str) -> Result<HumanoidArms> {
        Ok(HumanoidArms {
            state_cycle: [1.0; 10],
            state_frames: [1; 10],
            ..Default::default()
        })
    }
    fn animator(&self, _: &str) -> Result<Vec<Skip>> {
        Ok(animator_schema(&json!({})))
    }
}
fn schema() -> PlayerSchema {
    PlayerSchema {
        assets: Arc::new(Assets),
        inventory: Arc::new(PlayerInventoryWireLayout::new(&[], 0, 0).unwrap()),
        effects_animator: animator_schema(&json!({})),
        status: json!({"stats":{"maxHealth":{"baseValue":100}},
            "resources":{"health":{"maxStat":"maxHealth","initialValue":100}}}),
        resources: vec!["health".into()],
        meta_bound_box: [-4.0, -4.0, 4.0, 4.0],
    }
}
fn item() -> ActiveItemState {
    let mut item = super::super::active_item::tests::sample_item();
    item.name = "fixture-sword".into();
    item.damage_sources.push(
        DamageSource::from_json(&json!({"poly":[[-2,-2],[2,-2],[2,2],[-2,2]],
        "damage":20,"damageSourceKind":"physical","sourceEntityId":123,"teamType":"enemy"}))
        .unwrap(),
    );
    item
}
fn descriptor(d: &ItemDescriptor) -> Arc<[u8]> {
    let mut w = DataWriter::new();
    d.write(&mut w).unwrap();
    w.into_inner().into()
}
fn full_player(team_number: u16) -> Vec<u8> {
    let mut w = DataWriter::new();
    w.write_bool(true);
    w.write_vlq_u64(0);
    w.write_bool(false);
    w.write_vlq_i64(0);
    w.write_vlq_i64(0);
    w.write_string("Fixture");
    w.write_string("human");
    w.write_u8(0);
    for _ in 0..13 {
        w.write_string("");
    }
    for _ in 0..4 {
        w.write_f32(0.0);
    }
    w.write_u32(0);
    w.write_bool(false);
    EntityDamageTeam::new(TeamType::Pvp, team_number).write(&mut w);
    w.write_vlq_u64(0);
    w.write_string("");
    w.write_vlq_u64(0);
    w.write_string("Idle");
    for _ in 0..10 {
        ItemDescriptor::empty().write(&mut w).unwrap();
    }
    w.write_vlq_u64(0);
    w.write_vlq_u64(0);
    w.write_u8(0);
    for _ in 0..4 {
        ItemDescriptor::empty().write(&mut w).unwrap();
    }
    let item = item();
    item.descriptor().write(&mut w).unwrap();
    w.write_raw(&item.net_state().unwrap().store());
    ItemDescriptor::empty().write(&mut w).unwrap();
    for _ in 0..4 {
        w.write_vlq_i64(0);
    }
    w.write_bool(false);
    w.write_bool(false);
    for _ in 0..8 {
        ItemDescriptor::empty().write(&mut w).unwrap();
    }
    w.write_json(&Value::Null).unwrap();
    w.write_vlq_i64(0);
    w.write_string("");
    w.write_bool(false);
    w.write_string("");
    w.write_raw(include_bytes!(
        "../../../tests/fixtures/actor-movement-initial-747.bin"
    ));
    w.write_vlq_u64(0); // EffectEmitter singleton data field.
    w.write_raw(&Animator::new(&json!({}), "/").unwrap().net_state().store());
    w.write_vlq_u64(0);
    w.write_f32(100.0);
    w.write_bool(false); // StatCollection
    w.write_vlq_u64(1);
    w.write_string("fixture");
    w.write_json(&json!([1, 2])).unwrap(); // untagged JsonObject
    w.write_string("");
    // UniqueEffectMetadata: duration fixed-point, maxDuration float, Maybe<EntityId>.
    w.write_vlq_u64(1);
    w.write_vlq_u64(1);
    let mut metadata = DataWriter::new();
    metadata.write_vlq_i64(250);
    metadata.write_f32(3.0);
    metadata.write_bool(false);
    w.write_bytes(&metadata.into_inner());
    w.write_vlq_u64(0); // Status animators
    w.write_vlq_u64(0); // Tech animators
    w.write_bool(true);
    w.write_i32(6); // Walk, 32-bit enum
    w.write_string("");
    w.write_vlq_i64(40);
    w.write_vlq_i64(-20);
    w.write_bool(false);
    w.write_bool(false);
    w.into_inner()
}
pub(crate) fn player_fixture() -> (PlayerSchema, Player) {
    let schema = schema();
    let mut player = Player::new(&schema).unwrap();
    player.apply(&full_player(1), &schema).unwrap();
    (schema, player)
}
fn position(player: &mut Player, schema: &PlayerSchema, x: f32) {
    let mut w = DataWriter::new();
    w.write_bool(false);
    w.write_vlq_u64(15);
    w.write_vlq_u64(3);
    super::super::actor_wire::write_fixed(&mut w, x, 0.0125).unwrap();
    w.write_vlq_u64(4);
    w.write_vlq_i64(0);
    w.write_vlq_u64(28);
    w.write_bool(false);
    w.write_u8(0);
    w.write_u8(0);
    player.apply(&w.into_inner(), schema).unwrap();
    player.tick(1.0 / 60.0);
}
#[test]
fn archived_actor_store_and_sparse_updates_preserve_motion_fields() {
    let mut movement = Movement::default();
    let mut r = StateReader::new(include_bytes!(
        "../../../tests/fixtures/actor-movement-initial-747.bin"
    ));
    movement.read(&mut r, true, true).unwrap();
    r.finish().unwrap();
    assert!(!movement.poly.vertexes.is_empty());
    let old_velocity = movement.velocity;
    let mut w = DataWriter::new();
    w.write_vlq_u64(3);
    w.write_vlq_i64(400);
    w.write_u8(0);
    let bytes = w.into_inner();
    let mut r = StateReader::new(&bytes);
    movement.read(&mut r, false, true).unwrap();
    r.finish().unwrap();
    assert_eq!(movement.position.x, 5.0);
    assert_eq!(movement.velocity, old_velocity);
}
#[test]
fn player_full_store_pvp_authority_and_component_deltas() {
    let schema = schema();
    let mut a = Player::new(&schema).unwrap();
    let mut b = Player::new(&schema).unwrap();
    a.apply(&full_player(1), &schema).unwrap();
    b.apply(&full_player(2), &schema).unwrap();
    assert_eq!(a.metadata.elements.len(), 1);
    assert_eq!(a.parent_state, Some(6));
    // canUseTool gates the Lounge state, not arbitrary actor attachments.
    assert!(a.movement.anchored);
    assert!(
        !a.combatant(-65536, 1, false)
            .unwrap()
            .damage_sources
            .is_empty()
    );
    a.apply(&[0, 1, 10, 0], &schema).unwrap();
    assert!(
        a.combatant(-65536, 1, false)
            .unwrap()
            .damage_sources
            .is_empty()
    );
    a.apply(&[0, 1, 7, 0], &schema).unwrap();
    assert!(!a.combatant(-65536, 1, false).unwrap().hittable);
    a.apply(&[0, 1, 0, 0], &schema).unwrap();
    position(&mut a, &schema, 0.0);
    position(&mut b, &schema, 1.0);
    let geometry = WorldGeometry::new(64, 64);
    let ca = a.combatant(-65536, 1, false).unwrap();
    let cb = b.combatant(-131072, 2, false).unwrap();
    assert_eq!(ca.damage_sources[0].source_entity_id, -65536);
    assert_eq!(ca.damage_sources[0].team, a.team);
    let hits = DamageManager::new().update(
        geometry,
        0.0,
        &[ca.clone(), cb.clone()],
        |_| true,
        |_, _| false,
    );
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|hit| hit.apply_damage));
    let mut same_owner = cb.clone();
    same_owner.owner = 1;
    assert!(
        DamageManager::new()
            .update(
                geometry,
                0.0,
                &[ca.clone(), same_owner],
                |_| true,
                |_, _| false
            )
            .is_empty()
    );
    let mut server_target = cb;
    server_target.owner = 0;
    assert!(
        DamageManager::new()
            .update(geometry, 0.0, &[ca, server_target], |_| true, |_, _| false)
            .is_empty()
    );
    // Tech suppression is the last field in the last Player component.
    a.apply(&[0, 19, 7, 1, 0, 0], &schema).unwrap();
    a.tick(1.0 / 60.0);
    assert!(
        a.combatant(-65536, 1, false)
            .unwrap()
            .damage_sources
            .is_empty()
    );
    assert!(!a.combatant(-65536, 1, true).unwrap().hittable);
    // Death is a replicated resource, not inferred from the animation state.
    let mut w = DataWriter::new();
    w.write_raw(&[0, 18, 1, 2]);
    w.write_f32(0.0);
    w.write_raw(&[0, 0, 0]);
    b.apply(&w.into_inner(), &schema).unwrap();
    b.tick(1.0 / 60.0);
    let dead = b.combatant(-131072, 2, false).unwrap();
    assert!(!dead.hittable);
    assert!(dead.damage_sources.is_empty());
}
#[test]
fn net_item_delta_replacement_shields_and_atomic_rejection() {
    let schema = schema();
    let mut p = Player::new(&schema).unwrap();
    p.apply(&full_player(1), &schema).unwrap();
    position(&mut p, &schema, 0.0);
    let mut next = item();
    next.item_shield_polys = vec![vec![[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]]];
    let old = NetState::NetItem {
        descriptor: descriptor(&item().descriptor()),
        item: Some(Box::new(item().net_state().unwrap())),
    };
    let new = NetState::NetItem {
        descriptor: descriptor(&next.descriptor()),
        item: Some(Box::new(next.net_state().unwrap())),
    };
    let mut w = DataWriter::new();
    w.write_raw(&[0, 12, 1]);
    w.write_raw(&new.delta(&old).unwrap());
    w.write_raw(&[0, 0]);
    let delta = w.into_inner();
    p.apply(&delta, &schema).unwrap();
    p.tick(1.0 / 60.0);
    assert_eq!(p.combatant(-65536, 1, false).unwrap().shield_polys.len(), 1);
    let previous = p.hands[0].item.as_ref().unwrap().item_shield_polys.clone();
    let mut bad = delta.clone();
    bad.pop();
    assert!(p.apply(&bad, &schema).is_err());
    assert_eq!(
        p.hands[0].item.as_ref().unwrap().item_shield_polys,
        previous
    );
    let empty = NetState::NetItem {
        descriptor: descriptor(&ItemDescriptor::empty()),
        item: None,
    };
    let mut w = DataWriter::new();
    w.write_raw(&[0, 12, 1]);
    w.write_raw(&empty.delta(&new).unwrap());
    w.write_raw(&[0, 0]);
    p.apply(&w.into_inner(), &schema).unwrap();
    assert!(p.hands[0].item.is_none());
}
#[test]
fn stat_modifiers_and_dynamic_metadata_deltas_keep_framing() {
    let schema = schema();
    let mut p = Player::new(&schema).unwrap();
    p.apply(&full_player(1), &schema).unwrap();
    let mut w = DataWriter::new();
    w.write_raw(&[0, 18, 1, 1, 2, 0]);
    w.write_u32(7);
    w.write_vlq_u64(1);
    w.write_u8(1);
    w.write_string("invulnerable");
    w.write_f32(1.0);
    w.write_raw(&[0, 0, 0, 0]);
    p.apply(&w.into_inner(), &schema).unwrap();
    assert!(!p.combatant(-65536, 1, false).unwrap().hittable);
    // Dynamic metadata element 1, duration-only delta; then tech component.
    p.apply(&[0, 18, 4, 0, 2, 1, 100, 0, 0, 0, 19, 2, 0, 0, 0], &schema)
        .unwrap();
    assert!(p.parent_state.is_none());
}

/// Regression (audit D1): NetElementDynamicGroup::readNetDelta reads an
/// ElementChange Variant whose ElementAddition / ElementRemoval carry
/// ElementId as a raw uint32, not VLQ.
#[test]
fn dynamic_group_addition_and_removal_ids_are_raw_u32() {
    let schema = schema();
    let mut p = Player::new(&schema).unwrap();
    p.apply(&full_player(1), &schema).unwrap();
    assert!(p.metadata.elements.contains_key(&1));
    let mut w = DataWriter::new();
    // Player delta: field 18 (StatusController), its field 4 (metadata group).
    w.write_raw(&[0, 18, 4]);
    w.write_bool(false); // not a full dynamic-group store
    // ElementAddition(300, store): code 1, Variant index 2, u32 id, ByteArray.
    w.write_vlq_u64(1);
    w.write_u8(2);
    w.write_u32(300);
    let mut metadata = DataWriter::new();
    metadata.write_vlq_i64(500);
    metadata.write_f32(5.0);
    metadata.write_bool(true);
    metadata.write_i32(-65536);
    w.write_bytes(&metadata.into_inner());
    // ElementRemoval(1): code 1, Variant index 1, u32 id.
    w.write_vlq_u64(1);
    w.write_u8(1);
    w.write_u32(1);
    w.write_vlq_u64(0); // dynamic group end
    w.write_vlq_u64(0); // StatusController group end
    w.write_vlq_u64(0); // Player group end
    p.apply(&w.into_inner(), &schema).unwrap();
    assert!(p.valid());
    assert_eq!(
        p.metadata.elements.keys().copied().collect::<Vec<_>>(),
        vec![300]
    );
    // The added element accepts a field delta addressed by code id+1.
    let mut w = DataWriter::new();
    w.write_raw(&[0, 18, 4]);
    w.write_bool(false);
    w.write_vlq_u64(301);
    w.write_raw(&[1, 100, 0]);
    w.write_raw(&[0, 0, 0]);
    p.apply(&w.into_inner(), &schema).unwrap();
    assert!(p.combatant(-65536, 1, false).is_some());
}

#[test]
fn damage_and_force_lists_decode_the_original_value_layouts() {
    let source = DamageSource::from_json(
        &json!({"line":[[1,2],[3,4]],"damage":17,"teamType":"pvp","teamNumber":2,
        "sourceEntityId":-65536,"statusEffects":[{"effect":"burning","duration":2.5}],
        "damageRepeatGroup":"blade","damageRepeatTimeout":0.2,"knockback":[2,3],"rayCheck":true}),
    )
    .unwrap();
    let bytes = crate::combat::source::write_damage_source_list(&[source.clone()]).unwrap();
    let mut r = DataReader::new(&bytes);
    assert_eq!(sources(&mut r).unwrap(), vec![source]);
    r.finish().unwrap();
    let values = vec![
        json!({"type":"DirectionalForceRegion","rectRegion":[-1,-1,1,1],"controlForce":10,
        "xTargetVelocity":5,"categoryWhitelist":["monster"]}),
        json!({"type":"RadialForceRegion","center":[1,2],"outerRadius":4,"innerRadius":1,
            "controlForce":20,"targetRadialVelocity":3}),
    ];
    let bytes = crate::entity::physics::force_regions::encode_force_regions(&values).unwrap();
    let mut r = DataReader::new(&bytes);
    let decoded = forces(&mut r).unwrap();
    r.finish().unwrap();
    assert_eq!(
        crate::entity::physics::force_regions::encode_force_regions(&decoded).unwrap(),
        bytes
    );
}

#[test]
fn client_projectile_replication_produces_sweeps_without_master_simulation() {
    use crate::assets::{AssetDatabase, AssetDatabaseOptions, source::DirectoryAssetSource};
    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir =
        Temp(std::env::temp_dir().join(format!("flux-client-projectile-{}", crate::runtime::process_id())));
    std::fs::create_dir_all(dir.0.join("projectiles")).unwrap();
    let movement = json!({"mass":1,"gravityMultiplier":1,"liquidBuoyancy":0,"airBuoyancy":0,
        "bounceFactor":0,"stopOnFirstBounce":false,"enableSurfaceSlopeCorrection":true,
        "slopeSlidingFactor":0,"maxMovementPerStep":0.4,"maximumCorrection":3,
        "collisionPoly":[[-0.5,-1],[0.5,-1],[0.5,1],[-0.5,1]],"stickyCollision":false,"stickyForce":0,
        "airFriction":0,"liquidFriction":0,"groundFriction":20,"collisionEnabled":true,
        "frictionEnabled":true,"gravityEnabled":true,"ignorePlatformCollision":false,
        "maximumPlatformCorrection":0.25,"maximumPlatformCorrectionVelocityFactor":0.03,"restDuration":0});
    for (name, value) in [
        ("default_movement.config", movement),
        ("projectiles/physics.config", json!({"default":{}})),
        (
            "fixture.projectile",
            json!({"projectileName":"fixture","image":"fixture.png","power":7,"speed":30,"scripts":["/must-not-run.lua"]}),
        ),
    ] {
        std::fs::write(dir.0.join(name), serde_json::to_vec(&value).unwrap()).unwrap();
    }
    let assets = AssetDatabase::from_sources(
        vec![Arc::new(DirectoryAssetSource::open(&dir.0, &[]).unwrap())],
        AssetDatabaseOptions::default(),
    )
    .unwrap();
    let db = super::super::projectile::ProjectileDatabase::load(&assets).unwrap();
    let mut source = db.create("fixture", &json!({"powerMultiplier":2})).unwrap();
    source.set_source_entity(-65536, false);
    source.set_team(EntityDamageTeam::new(TeamType::Pvp, 1));
    source.set_initial_position([5.0, 5.0]);
    source.set_initial_direction([1.0, 0.0]);
    let before = source.net_state().unwrap();
    let geometry = WorldGeometry::new(64, 64);
    let mut mirror = ClientProjectile::new(&source.net_store().unwrap(), &db, geometry).unwrap();
    mirror.apply(&before.full()).unwrap();
    source.mc.position = [10.0, 5.0];
    mirror
        .apply(&source.net_state().unwrap().top_delta(&before).unwrap())
        .unwrap();
    mirror.tick(1.0 / 60.0);
    let c = mirror.combatant(-65535, 1, geometry).unwrap().unwrap();
    assert_eq!(c.damage_sources.len(), 1);
    assert_eq!(c.damage_sources[0].source_entity_id, -65536);
    assert_eq!(c.damage_sources[0].damage, 14.0);
    assert!(matches!(
        c.damage_sources[0].damage_area,
        crate::combat::DamageArea::Line(_)
    ));
    assert_eq!(mirror.projectile.position(), [10.0, 5.0]);
    mirror.tick(1.0 / 60.0);
    assert_eq!(mirror.projectile.position(), [10.0, 5.0]);
    assert!(matches!(
        mirror
            .combatant(-65535, 1, geometry)
            .unwrap()
            .unwrap()
            .damage_sources[0]
            .damage_area,
        crate::combat::DamageArea::Poly(_)
    ));
    mirror.invalidate();
    assert!(mirror.combatant(-65535, 1, geometry).unwrap().is_none());
    assert!(mirror.force_regions().is_empty());
}

/// OpenStarbound's SecretBroadcastPublicKey and SE_VOICE_SIGNING_KEY tags.
#[test]
fn animator_tags_accept_binary_strings() {
    let mut w = DataWriter::new();
    w.write_vlq_u64(1);
    w.write_u8(0);
    w.write_bytes(b"\0SE_VOICE_SIGNING_KEY");
    w.write_bytes(&[0x05, 0x20, 0x00, 0x1d, 0xd2, 0x8a, 0xd6]);
    w.write_bool(true);
    let bytes = w.into_inner();
    let mut r = StateReader::new(&bytes);
    Skip::StringMap.read(&mut r, true).unwrap();
    assert!(r.read_bool().unwrap());
    r.finish().unwrap();
}

/// A client that enters later starts from what all changes add up to: here
/// another held item, a moved player, stat modifiers and dynamic elements.
#[test]
fn full_state_holds_every_change_since_the_first_one() {
    let schema = schema();
    let first = full_player(1);
    let mut player = Player::new(&schema).unwrap();
    player.apply(&first, &schema).unwrap();
    assert_eq!(player.full_state().unwrap(), first);

    position(&mut player, &schema, 12.5);
    // Both hands: the item goes from the first to the second.
    let empty = NetState::NetItem { descriptor: descriptor(&ItemDescriptor::empty()), item: None };
    let held = NetState::NetItem {
        descriptor: descriptor(&item().descriptor()),
        item: Some(Box::new(item().net_state().unwrap())),
    };
    let mut w = DataWriter::new();
    w.write_raw(&[0, 12, 1]);
    w.write_raw(&empty.delta(&held).unwrap());
    w.write_u8(2);
    w.write_raw(&held.delta(&empty).unwrap());
    w.write_raw(&[0, 0]);
    player.apply(&w.into_inner(), &schema).unwrap();
    // Stat modifier groups 7 and 8 are set, 7 again, then 8 is removed.
    let mut w = DataWriter::new();
    w.write_raw(&[0, 18, 1, 1]);
    for (group, amount) in [(7, 1.0), (8, 1.0), (7, 2.0)] {
        w.write_raw(&[2, 0]);
        w.write_u32(group);
        w.write_vlq_u64(1);
        w.write_u8(1);
        w.write_string("maxHealth");
        w.write_f32(amount);
    }
    w.write_raw(&[2, 1]);
    w.write_u32(8);
    // Metadata: element 300 is added and changed, element 1 removed.
    w.write_raw(&[0, 0, 4, 0, 1, 2]);
    w.write_u32(300);
    let mut metadata = DataWriter::new();
    metadata.write_vlq_i64(500);
    metadata.write_f32(5.0);
    metadata.write_bool(false);
    w.write_bytes(&metadata.into_inner());
    w.write_raw(&[1, 1]);
    w.write_u32(1);
    w.write_vlq_u64(301);
    w.write_raw(&[1, 100, 0]);
    w.write_raw(&[0, 0, 0]);
    player.apply(&w.into_inner(), &schema).unwrap();

    let state = player.full_state().unwrap();
    let mut late = Player::new(&schema).unwrap();
    late.apply(&state, &schema).unwrap();
    assert_eq!(late.full_state().unwrap(), state);
    assert_eq!(late.movement.position, player.movement.position);
    assert!(late.hands[0].item.is_none());
    assert!(late.hands[1].item.is_some());
    assert_eq!(late.stats.resource_max("health").unwrap(), Some(102.0));
    assert_eq!(late.metadata.elements.keys().copied().collect::<Vec<_>>(), [300]);
    // Changes that go on arriving fit both.
    let mut w = DataWriter::new();
    w.write_raw(&[0, 12, 2]);
    let mut next = item();
    next.arm_angle = 1.0;
    let turned = NetState::NetItem { descriptor: descriptor(&item().descriptor()), item: Some(Box::new(next.net_state().unwrap())) };
    w.write_raw(&turned.delta(&held).unwrap());
    w.write_raw(&[0, 0]);
    let change = w.into_inner();
    for p in [&mut player, &mut late] { p.apply(&change, &schema).unwrap(); }
    assert_eq!(late.full_state(), player.full_state());
    // A state that could not be read is not passed on.
    assert!(player.apply(&[0, 200], &schema).is_err());
    assert!(player.full_state().is_none());
}
