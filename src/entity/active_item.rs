//! Vanilla `ActiveItem` (master side, server-owned holders such as
//! NPCs) and the Humanoid arm geometry its scripts need
//! (`Humanoid::primaryArmPosition` & co., `getBobYOffset`).
//!
//! The item script runs in the gameplay Lua status lane with the owner's
//! frame (status, mcontroller, entity) plus `activeItem`, `item`, `config`
//! and `animator` bound to this state (see gameplay_lua::world_runtime).

use super::{animator::Animator, net_state::{self as net, NetState}};
use crate::root::{ItemDescriptor, RustRoot};
use anyhow::{Context, Result};
use serde_json::{Map as JsonMap, Value as JsonValue, json};
use std::{collections::BTreeMap, sync::Arc};

/// FireModeNames order.
pub const FIRE_MODES: [&str; 3] = ["none", "primary", "alt"];

static NEXT_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct ActiveItemState {
    /// Unique per constructed item (script context identity).
    pub generation: u64,
    pub name: String,
    pub count: u64,
    pub directory: String,
    pub config: Arc<JsonValue>,
    pub parameters: JsonMap<String, JsonValue>,
    /// `instanceValues` (config merged with parameters), refreshed on write.
    pub instance: Arc<JsonValue>,
    pub scripts: Vec<String>,
    pub script_delta: u32,
    pub two_handed: bool,
    pub animator: Animator,
    pub holding_item: bool,
    pub back_arm_frame: Option<String>,
    pub front_arm_frame: Option<String>,
    pub two_handed_grip: bool,
    pub recoil: bool,
    pub outside_of_hand: bool,
    pub arm_angle: f32,
    pub facing_direction: Option<i8>,
    pub damage_sources: Vec<crate::combat::DamageSource>,
    pub item_damage_sources: Vec<crate::combat::DamageSource>,
    pub shield_polys: Vec<Vec<[f32; 2]>>,
    pub item_shield_polys: Vec<Vec<[f32; 2]>>,
    pub force_regions: Vec<JsonValue>,
    pub item_force_regions: Vec<JsonValue>,
    pub scripted_animation_parameters: BTreeMap<String, JsonValue>,
    pub current_fire_mode: usize,
    pub script_failed: bool,
}

fn fetch_json(root: &RustRoot, value: &JsonValue, directory: &str) -> Result<JsonValue> {
    match value {
        JsonValue::String(path) => {
            let path = crate::assets::AssetReference::relative_to(directory, path)?.join();
            Ok(root.assets().read_json(&path).with_context(|| format!("read ActiveItem asset '{path}'"))?.as_ref().clone())
        }
        other => Ok(other.clone()),
    }
}

impl ActiveItemState {
    /// The images of `Item::setIconDrawables`: centred, and at most 16 pixels
    /// wide and high.
    pub fn icon_drawables(&self, root: &RustRoot) -> Result<Vec<super::animator::ImageDrawable>> {
        use super::animator::ImageDrawable;
        let assets = root.assets().as_ref();
        let icon = self.instance.get("inventoryIcon").filter(|icon| !icon.is_null()).unwrap_or(root.items().missing_icon());
        let image = |value: Option<&JsonValue>, position: [f32; 2]| -> Result<ImageDrawable> {
            let path = value.and_then(JsonValue::as_str).context("inventoryIcon image must be a string")?;
            ImageDrawable::make(assets, crate::assets::AssetReference::relative_to(&self.directory, path)?.join(), 1.0, true, position)
        };
        let mut drawables = match icon.as_array() {
            Some(parts) => parts.iter().map(|part| {
                let at = |axis: usize| part.get("position").and_then(|p| p.get(axis)).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
                image(part.get("image"), [at(0), at(1)])
            }).collect::<Result<Vec<_>>>()?,
            None => vec![image(Some(icon), [0.0, 0.0])?],
        };
        if let Some([x0, y0, x1, y1]) = ImageDrawable::bound_box_all(assets, &drawables, true)? {
            let zoom = 16.0 / (x1 - x0).max(y1 - y0);
            for drawable in &mut drawables {
                drawable.position = [drawable.position[0] - (x0 + x1) / 2.0, drawable.position[1] - (y0 + y1) / 2.0];
                if zoom < 1.0 { drawable.scale(zoom); }
            }
        }
        Ok(drawables)
    }

    /// `ItemDatabase::item(descriptor, level, seed)` + `ActiveItem::ActiveItem`
    /// + the master part of `ActiveItem::init`.
    pub fn new(root: &RustRoot, descriptor: &ItemDescriptor, level: f32, seed: u64) -> Result<Self> {
        let resolved = root.items().resolve_config(descriptor, Some(f64::from(level)), Some(seed))?;
        Self::from_resolved(root,descriptor,resolved)
    }

    /// ItemDatabase::item(descriptor), without NPC generation overrides.
    pub(crate) fn from_net_descriptor(root: &RustRoot, descriptor: &ItemDescriptor) -> Result<Self> {
        Self::from_resolved(root,descriptor,root.items().resolve_config(descriptor,None,None)?)
    }

    fn from_resolved(root: &RustRoot, descriptor: &ItemDescriptor, resolved: crate::item::ResolvedItemConfig) -> Result<Self> {
        let directory = format!("{}/", resolved.directory.trim_end_matches('/'));
        let parameters = resolved.parameters.as_object().cloned().unwrap_or_default();
        let instance = crate::starbound_lua::host::json_merge(resolved.config.as_ref().clone(), JsonValue::Object(parameters.clone()));
        let animation = instance.get("animation").cloned().unwrap_or(JsonValue::Null);
        let mut animation_config = if animation.is_null() { json!({}) } else { fetch_json(root, &animation, &directory)? };
        if let Some(custom) = instance.get("animationCustom").filter(|v| !v.is_null()) {
            animation_config = crate::starbound_lua::host::json_merge(animation_config, custom.clone());
        }
        let mut animator = Animator::new(&animation_config, &directory)?;
        if let Some(parts) = instance.get("animationParts").and_then(JsonValue::as_object) {
            for (part, image) in parts {
                if let Some(image) = image.as_str() {
                    if let Err(error) = animator.set_tag(Some(part), "partImage", Some(image)) {
                        tracing::debug!(item = %descriptor.name(), %part, %error, "animationParts entry without animator part");
                    }
                }
            }
        }
        let scripted_animation_parameters = resolved.config.get("scriptedAnimationParameters").and_then(JsonValue::as_object)
            .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
        let scripts = instance.get("scripts").and_then(JsonValue::as_array)
            .map(|a| a.iter().filter_map(JsonValue::as_str)
                .filter_map(|s| crate::assets::AssetReference::relative_to(&directory, s).ok().map(|r| r.join())).collect())
            .unwrap_or_default();
        let two_handed = instance.get("twoHanded").and_then(JsonValue::as_bool).unwrap_or(false);
        Ok(Self {
            generation: NEXT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            name: descriptor.name().to_owned(),
            count: descriptor.count().max(1),
            script_delta: instance.get("scriptDelta").and_then(JsonValue::as_u64).unwrap_or(1) as u32,
            instance: Arc::new(instance),
            directory,
            config: resolved.config.clone(),
            parameters,
            scripts,
            two_handed,
            animator,
            holding_item: true,
            back_arm_frame: None,
            front_arm_frame: None,
            two_handed_grip: two_handed,
            recoil: false,
            outside_of_hand: false,
            arm_angle: 0.0,
            facing_direction: None,
            damage_sources: Vec::new(),
            item_damage_sources: Vec::new(),
            shield_polys: Vec::new(),
            item_shield_polys: Vec::new(),
            force_regions: Vec::new(),
            item_force_regions: Vec::new(),
            scripted_animation_parameters,
            current_fire_mode: 0,
            script_failed: false,
        })
    }

    /// `Item::descriptor`.
    pub fn descriptor(&self) -> ItemDescriptor {
        ItemDescriptor::new(&self.name, self.count, JsonValue::Object(self.parameters.clone()))
            .unwrap_or_else(|_| ItemDescriptor::empty())
    }

    /// `Item::setInstanceValue`.
    pub fn set_instance_value(&mut self, key: &str, value: JsonValue) {
        self.parameters.insert(key.to_owned(), value);
        self.instance = Arc::new(crate::starbound_lua::host::json_merge(self.config.as_ref().clone(), JsonValue::Object(self.parameters.clone())));
    }

    /// ActiveItem NetElement group (constructor registration order).
    pub fn net_state(&self) -> Result<NetState> {
        use super::creature::{fixed, maybe_string};
        let polys = |list: &[Vec<[f32; 2]>]| NetState::scalar(net::bytes(|w| {
            w.write_vlq_u64(list.len() as u64);
            for poly in list {
                w.write_vlq_u64(poly.len() as u64);
                for v in poly { w.write_f32(v[0]); w.write_f32(v[1]); }
            }
        }));
        let forces = |list: &[JsonValue]| -> Result<NetState> {
            Ok(if list.is_empty() { net::uint(0) } else {
                NetState::scalar(super::physics::force_regions::encode_force_regions(list)?)
            })
        };
        let mut w = crate::network::protocol::data_stream::DataWriter::new();
        w.write_vlq_u64(self.scripted_animation_parameters.len() as u64);
        for (k, v) in &self.scripted_animation_parameters {
            w.write_u8(0);
            w.write_string(k);
            w.write_json(v)?;
        }
        Ok(NetState::Group(vec![
            self.animator.net_state(),
            net::boolean(self.holding_item),
            maybe_string(self.back_arm_frame.as_deref()),
            maybe_string(self.front_arm_frame.as_deref()),
            net::boolean(self.two_handed_grip),
            net::boolean(self.recoil),
            net::boolean(self.outside_of_hand),
            fixed(self.arm_angle, 0.01)?,
            // NetElementData<Maybe<Direction>> (Left = 0, Right = 1).
            NetState::scalar(net::bytes(|w| match self.facing_direction {
                Some(d) => { w.write_bool(true); w.write_u8(u8::from(d > 0)); }
                None => w.write_bool(false),
            })),
            NetState::scalar(crate::combat::source::write_damage_source_list(&self.damage_sources)?),
            NetState::scalar(crate::combat::source::write_damage_source_list(&self.item_damage_sources)?),
            polys(&self.shield_polys),
            polys(&self.item_shield_polys),
            forces(&self.force_regions)?,
            forces(&self.item_force_regions)?,
            NetState::Map(w.into_inner().into()),
        ]))
    }
}

/// Humanoid config values the arm geometry uses (`Humanoid::Humanoid`),
/// already divided by TilePixels.
#[derive(Debug, Clone, Default)]
pub struct HumanoidArms {
    pub mouth_offset: [f32; 2],
    pub front_arm_rotation_center: [f32; 2],
    pub back_arm_rotation_center: [f32; 2],
    pub front_hand_position: [f32; 2],
    pub back_arm_offset: [f32; 2],
    pub run_fall_offset: f32,
    pub jump_bob: f32,
    pub duck_offset: f32,
    pub sit_offset: f32,
    pub lay_offset: f32,
    pub walk_bob: Vec<f32>,
    pub run_bob: Vec<f32>,
    pub swim_bob: Vec<f32>,
    /// HumanoidTiming stateCycle / stateFrames (Humanoid::State order).
    pub state_cycle: [f32; 10],
    pub state_frames: [u32; 10],
}

impl HumanoidArms {
    pub fn from_config(root: &RustRoot, config: &JsonValue) -> Self {
        let px = |key: &str| -> [f32; 2] {
            config.get(key).and_then(JsonValue::as_array)
                .map(|a| [a.first().and_then(JsonValue::as_f64).unwrap_or(0.0) as f32 / 8.0,
                          a.get(1).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32 / 8.0])
                .unwrap_or([0.0, 0.0])
        };
        let num = |key: &str| config.get(key).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32 / 8.0;
        let list = |key: &str| config.get(key).and_then(JsonValue::as_array)
            .map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32 / 8.0).collect()).unwrap_or_default();
        // HumanoidTiming: humanoidTiming object, else /humanoid.config's.
        let fallback = root.assets().read_json("/humanoid.config").ok();
        let timing = config.get("humanoidTiming").filter(|t| t.is_object()).cloned()
            .or_else(|| fallback.as_ref().and_then(|c| c.get("humanoidTiming").cloned()))
            .unwrap_or(JsonValue::Null);
        let mut state_cycle = [1.0f32; 10];
        let mut state_frames = [1u32; 10];
        if let Some(c) = timing.get("stateCycle").and_then(JsonValue::as_array) {
            for (i, v) in c.iter().take(10).enumerate() { state_cycle[i] = v.as_f64().unwrap_or(1.0) as f32; }
        }
        if let Some(f) = timing.get("stateFrames").and_then(JsonValue::as_array) {
            for (i, v) in f.iter().take(10).enumerate() { state_frames[i] = v.as_u64().unwrap_or(1).max(1) as u32; }
        }
        Self {
            mouth_offset: px("mouthOffset"),
            front_arm_rotation_center: px("frontArmRotationCenter"),
            back_arm_rotation_center: px("backArmRotationCenter"),
            front_hand_position: px("frontHandPosition"),
            back_arm_offset: px("backArmOffset"),
            run_fall_offset: num("runFallOffset"),
            jump_bob: num("jumpBob"),
            duck_offset: num("duckOffset"),
            sit_offset: num("sitOffset"),
            lay_offset: num("layOffset"),
            walk_bob: list("walkBob"),
            run_bob: list("runBob"),
            swim_bob: list("swimBob"),
            state_cycle,
            state_frames,
        }
    }
}

/// The Humanoid state the arm geometry depends on.
#[derive(Debug, Clone, Copy, Default)]
pub struct HumanoidPose {
    pub state: i64,
    pub animation_timer: f32,
    pub moving_backwards: bool,
    /// -1 left, 1 right.
    pub facing: i8,
    pub two_handed: bool,
    pub primary_holding: bool,
    pub alt_holding: bool,
}

fn add(a: [f32; 2], b: [f32; 2]) -> [f32; 2] { [a[0] + b[0], a[1] + b[1]] }
fn sub(a: [f32; 2], b: [f32; 2]) -> [f32; 2] { [a[0] - b[0], a[1] - b[1]] }
fn rotate(a: [f32; 2], angle: f32) -> [f32; 2] {
    let (s, c) = angle.sin_cos();
    [a[0] * c - a[1] * s, a[0] * s + a[1] * c]
}

impl HumanoidPose {
    /// `HumanoidTiming::stateSeq` + `getBodyStateSequence`.
    fn body_state_sequence(&self, arms: &HumanoidArms) -> usize {
        let state = self.state.clamp(0, 9) as usize;
        let cycle = arms.state_cycle[state].max(f32::EPSILON);
        let frames = arms.state_frames[state];
        let cyclic = matches!(state, 1 | 2 | 5);
        let timer = if cyclic { self.animation_timer % cycle } else { self.animation_timer };
        let seq = ((timer * frames as f32 / cycle) as i64).clamp(0, i64::from(frames) - 1) as usize + 1;
        if self.moving_backwards && matches!(state, 1 | 2) { frames as usize - seq + 1 } else { seq }
    }

    /// `Humanoid::getBobYOffset`.
    pub fn bob_y_offset(&self, arms: &HumanoidArms) -> f32 {
        let seq = self.body_state_sequence(arms);
        let at = |list: &[f32]| list.get(seq - 1).copied().unwrap_or(0.0);
        match self.state {
            2 => arms.run_fall_offset + at(&arms.run_bob),
            4 => arms.run_fall_offset,
            3 => arms.jump_bob,
            1 => at(&arms.walk_bob),
            5 => at(&arms.swim_bob),
            7 => arms.duck_offset,
            8 => arms.sit_offset,
            9 => arms.lay_offset,
            _ => 0.0,
        }
    }

    /// `Humanoid::primaryArmPosition` / `altArmPosition` (hand 0 / 1).
    pub fn arm_position(&self, arms: &HumanoidArms, hand: usize, facing: i8, arm_angle: f32, offset: [f32; 2]) -> [f32; 2] {
        let holding = if hand == 0 { self.primary_holding } else { self.alt_holding };
        if !holding { return [0.0, 0.0]; }
        let bob = [0.0, self.bob_y_offset(arms)];
        let front = if hand == 0 { facing < 0 || self.two_handed } else { facing > 0 };
        let center = if front {
            add(arms.front_arm_rotation_center, bob)
        } else {
            add(add(arms.back_arm_rotation_center, bob), arms.back_arm_offset)
        };
        let mut p = add(rotate(offset, arm_angle), center);
        if facing < 0 { p[0] = -p[0]; }
        p
    }

    /// `Humanoid::primaryHandOffset` / `altHandOffset`.
    pub fn hand_offset(&self, arms: &HumanoidArms, hand: usize, facing: i8) -> [f32; 2] {
        let front_center = if hand == 0 { facing < 0 || self.two_handed } else { !(facing < 0 || self.two_handed) };
        sub(arms.front_hand_position, if front_center { arms.front_arm_rotation_center } else { arms.back_arm_rotation_center })
    }

    /// `ActiveItem::handPosition(offset)` relative to the owner position.
    pub fn hand_position(&self, arms: &HumanoidArms, hand: usize, arm_angle: f32, offset: [f32; 2]) -> [f32; 2] {
        let facing = self.facing;
        self.arm_position(arms, hand, facing, arm_angle, add(offset, self.hand_offset(arms, hand, facing)))
    }
}

/// `ActiveItem::damageSources`: script damage sources plus item-space ones
/// rotated by the arm angle, flipped when facing left and moved to the hand.
pub fn damage_sources(item: &ActiveItemState, pose: &HumanoidPose, arms: &HumanoidArms, hand: usize) -> Vec<crate::combat::DamageSource> {
    use crate::combat::{DamageArea, geometry as geo};
    let mut out = item.damage_sources.clone();
    let hp = pose.hand_position(arms, hand, item.arm_angle, [0.0, 0.0]);
    for ds in &item.item_damage_sources {
        let mut ds = ds.clone();
        let transform = |p: geo::V| -> geo::V {
            let mut r = rotate([p.x, p.y], item.arm_angle);
            if pose.facing < 0 { r[0] = -r[0]; }
            geo::v(r[0] + hp[0], r[1] + hp[1])
        };
        match &mut ds.damage_area {
            DamageArea::Poly(poly) => {
                for v in &mut poly.vertexes { *v = transform(*v); }
                if pose.facing < 0 { poly.vertexes.reverse(); }
            }
            DamageArea::Line(line) => {
                line.min = transform(line.min);
                line.max = transform(line.max);
            }
        }
        out.push(ds);
    }
    out
}

/// Vanilla: ActiveItem::shieldPolys. The result is relative to the owner;
/// ToolUser::queryShieldHit adds the owner position exactly once.
pub fn shield_polys(item: &ActiveItemState, pose: &HumanoidPose, arms: &HumanoidArms, hand: usize) -> Vec<crate::combat::geometry::Poly> {
    use crate::combat::geometry::{Poly, v};
    let poly = |points: &Vec<[f32; 2]>| Poly::new(points.iter().map(|p| v(p[0], p[1])).collect());
    let mut out: Vec<_> = item.shield_polys.iter().map(poly).collect();
    let hp = pose.hand_position(arms, hand, item.arm_angle, [0.0, 0.0]);
    for points in &item.item_shield_polys {
        let mut p = poly(points);
        p.rotate(item.arm_angle);
        if pose.facing < 0 {
            for vertex in &mut p.vertexes { vertex.x = -vertex.x; }
            p.vertexes.reverse();
        }
        out.push(p.translated(v(hp[0], hp[1])));
    }
    out
}

/// Vanilla: ActiveItem::forceRegions. Script force regions are already in
/// world space; item Directional/Radial regions rotate, mirror, then move
/// to owner + hand. The original leaves item Gradient regions unchanged.
pub fn force_regions(item: &ActiveItemState, pose: &HumanoidPose, arms: &HumanoidArms, hand: usize, owner: [f32; 2])
    -> Result<Vec<super::physics::force_regions::ForceRegion>>
{
    use super::physics::force_regions::ForceRegion;
    let mut out = item.force_regions.iter().map(ForceRegion::from_json).collect::<Result<Vec<_>>>()?;
    let hp = add(owner, pose.hand_position(arms, hand, item.arm_angle, [0.0, 0.0]));
    for config in &item.item_force_regions {
        let mut region = ForceRegion::from_json(config)?;
        match &mut region {
            ForceRegion::Directional { region, .. } => {
                region.rotate(item.arm_angle);
                if pose.facing < 0 {
                    for p in &mut region.vertexes { p[0] = -p[0]; }
                    region.vertexes.reverse();
                }
                region.translate(hp);
            }
            ForceRegion::Radial { center, .. } => {
                *center = rotate(*center, item.arm_angle);
                if pose.facing < 0 { center[0] = -center[0]; }
                *center = add(*center, hp);
            }
            ForceRegion::Gradient { .. } => {}
        }
        out.push(region);
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) fn sample_item() -> ActiveItemState {
        ActiveItemState { generation: 1, name: "fixture".into(), count: 1, directory: "/".into(),
            config: Arc::new(json!({})), instance: Arc::new(json!({})), parameters: JsonMap::new(),
            scripts: Vec::new(), script_delta: 1, two_handed: false, animator: Animator::new(&json!({}), "/").unwrap(),
            holding_item: true, back_arm_frame: None, front_arm_frame: None, two_handed_grip: false,
            recoil: false, outside_of_hand: false, arm_angle: 0.0, facing_direction: None,
            damage_sources: Vec::new(), item_damage_sources: Vec::new(), shield_polys: Vec::new(),
            item_shield_polys: Vec::new(), force_regions: Vec::new(), item_force_regions: Vec::new(),
            scripted_animation_parameters: BTreeMap::new(), current_fire_mode: 0, script_failed: false }
    }
    fn arms() -> HumanoidArms {
        HumanoidArms { mouth_offset: [0.0; 2], front_arm_rotation_center: [0.5, 1.0], back_arm_rotation_center: [-0.5, 1.0],
            front_hand_position: [1.5, 1.0], state_cycle: [1.0; 10], state_frames: [1; 10], ..Default::default() }
    }
    fn close(a: [f32; 2], b: [f32; 2]) {
        assert!((a[0] - b[0]).abs() < 1e-5 && (a[1] - b[1]).abs() < 1e-5, "{a:?} != {b:?}");
    }
    #[test]
    fn shield_and_force_transforms_follow_active_item_cpp_spaces() {
        use super::super::physics::force_regions::ForceRegion;
        let reference: JsonValue = serde_json::from_str(include_str!("../../tests/fixtures/active-item-combat-747.json")).unwrap();
        let coords = |value: &JsonValue| [value[0].as_f64().unwrap() as f32, value[1].as_f64().unwrap() as f32];
        let check_poly = |points: &[[f32; 2]], value: &JsonValue| {
            let expected = value.as_array().unwrap();
            assert_eq!(points.len(), expected.len());
            for (point, expected) in points.iter().zip(expected) { close(*point, coords(expected)); }
        };
        let mut item = sample_item();
        item.arm_angle = std::f32::consts::FRAC_PI_2;
        item.shield_polys = vec![vec![[7.0, 8.0]]];
        item.item_shield_polys = vec![vec![[1.0, 1.0]]];
        let direct = json!({"type":"RadialForceRegion","center":[8,9],"outerRadius":4,
            "innerRadius":1,"targetRadialVelocity":3,"controlForce":10});
        let directional = json!({"type":"DirectionalForceRegion","polyRegion":[[1,1],[2,1],[1,2]],
            "xTargetVelocity":5,"controlForce":10});
        let radial = json!({"type":"RadialForceRegion","center":[1,1],"outerRadius":4,
            "innerRadius":1,"targetRadialVelocity":3,"controlForce":10});
        let gradient = json!({"type":"GradientForceRegion","rectRegion":[0,0,2,2],
            "gradient":[[0,0],[2,0]],"baseTargetVelocity":1,"baseControlForce":10});
        item.force_regions = vec![direct];
        item.item_force_regions = vec![directional, radial, gradient.clone()];
        for hand in 0..2 {
            for facing in [-1, 1] {
                let golden = reference["cases"].as_array().unwrap().iter()
                    .find(|case| case["hand"] == hand && case["facing"] == facing).unwrap();
                let pose = HumanoidPose { facing, primary_holding: true, alt_holding: true, ..Default::default() };
                // Reference arm/hand results at pi/2, independent of the Rust
                // transform under test (StarHumanoid::primary/altArmPosition).
                let hp = match (hand, facing) {
                    (0, -1) => [-0.5, 2.0], (0, 1) => [-0.5, 3.0],
                    (1, -1) => [0.5, 3.0], (1, 1) => [0.5, 2.0], _ => unreachable!(),
                };
                close(pose.hand_position(&arms(), hand, item.arm_angle, [0.0, 0.0]), hp);
                let shields = shield_polys(&item, &pose, &arms(), hand);
                for (poly, expected) in shields.iter().zip(golden["shields"].as_array().unwrap()) {
                    let points: Vec<_> = poly.vertexes.iter().map(|p| [p.x, p.y]).collect();
                    check_poly(&points, expected);
                }
                close([shields[0].vertexes[0].x, shields[0].vertexes[0].y], [7.0, 8.0]);
                close([shields[1].vertexes[0].x, shields[1].vertexes[0].y], [hp[0] - facing as f32, hp[1] + 1.0]);
                let forces = force_regions(&item, &pose, &arms(), hand, [10.0, 20.0]).unwrap();
                let ForceRegion::Radial { center, .. } = &forces[0] else { panic!() };
                close(*center, [8.0, 9.0]); // World-space list is untouched.
                close(*center, coords(&golden["directRadial"]));
                let ForceRegion::Directional { region, x_target, .. } = &forces[1] else { panic!() };
                check_poly(&region.vertexes, &golden["itemDirectional"]);
                let idx = if facing < 0 { 2 } else { 0 }; // Poly flip reverses winding.
                close(region.vertexes[idx], [10.0 + hp[0] - facing as f32, 21.0 + hp[1]]);
                assert_eq!(*x_target, Some(5.0)); // Velocity axes do not rotate.
                let ForceRegion::Radial { center, .. } = &forces[2] else { panic!() };
                close(*center, [10.0 + hp[0] - facing as f32, 21.0 + hp[1]]);
                close(*center, coords(&golden["itemRadial"]));
                assert_eq!(forces[3], ForceRegion::from_json(&gradient).unwrap());
                let ForceRegion::Gradient { region, .. } = &forces[3] else { panic!() };
                check_poly(&region.vertexes, &golden["itemGradient"]);
            }
        }
    }
    #[test]
    fn net_item_delta_codes_and_hand_position() {
        let group = |v: bool| NetState::Group(vec![net::boolean(v), net::boolean(false)]);
        let a = NetState::NetItem { descriptor: Arc::from(&b"d1"[..]), item: Some(Box::new(group(false))) };
        let b = NetState::NetItem { descriptor: Arc::from(&b"d1"[..]), item: Some(Box::new(group(true))) };
        let c = NetState::NetItem { descriptor: Arc::from(&b"d2"[..]), item: None };
        assert_eq!(a.store(), vec![b'd', b'1', 0, 0]);
        // Same descriptor: 3 + group delta (index 1 = true) + group end + 0.
        assert_eq!(b.delta(&a).unwrap(), vec![3, 1, 1, 0, 0]);
        // New descriptor, non-NetElement item: 1 + descriptor + 0.
        assert_eq!(c.delta(&b).unwrap(), vec![1, b'd', b'2', 0]);
        assert!(a.delta(&a).is_none());

        let arms = HumanoidArms { mouth_offset: [0.0; 2], front_arm_rotation_center: [0.5, 1.0], back_arm_rotation_center: [-0.5, 1.0],
            front_hand_position: [1.5, 1.0], state_cycle: [1.0; 10], state_frames: [1; 10], ..Default::default() };
        let pose = HumanoidPose { facing: 1, primary_holding: true, ..Default::default() };
        // Facing right, primary: back arm center (-0.5,1), hand offset (2,0).
        let p = pose.hand_position(&arms, 0, 0.0, [0.0, 0.0]);
        assert!((p[0] - 1.5).abs() < 1e-5 && (p[1] - 1.0).abs() < 1e-5, "{p:?}");
        let left = HumanoidPose { facing: -1, ..pose };
        let p = left.hand_position(&arms, 0, 0.0, [0.0, 0.0]);
        assert!((p[0] + 1.5).abs() < 1e-5, "{p:?}");
    }
}
