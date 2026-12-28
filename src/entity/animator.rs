//! Rust-owned NetworkedAnimator state. The wire schema follows the archived
//! setupNetStates order; state timers follow AnimatedPartSet, not frame count.
use super::net_state::{self as net, NetState};
use crate::{assets::AssetReference, network::protocol::data_stream::DataWriter};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone)]
struct StateType {
    field: usize,
    states: Vec<(String, Value)>,
    /// `stateTypeProperties` (AnimatedPartSet).
    properties: serde_json::Map<String, Value>,
    /// `StateType::enabled` (AnimatedPartSet).
    enabled: bool,
}
/// AnimatedPartSet `Part`: `partProperties` plus `partStates[stateType][state]`
/// = (partStateProperties, partStateFrameProperties).
#[derive(Debug, Clone, Default)]
struct PartDef {
    properties: serde_json::Map<String, Value>,
    part_states: BTreeMap<String, BTreeMap<String, (serde_json::Map<String, Value>, serde_json::Map<String, Value>)>>,
}
/// Row-major affine 2D transform `[a, b, tx, c, d, ty]` (Mat3F without the
/// constant last row).
pub type Affine = [f32; 6];
pub const AFFINE_IDENTITY: Affine = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
/// `a * b` (b applied first), as Vanilla `Mat3F::operator*`.
pub fn affine_mul(a: Affine, b: Affine) -> Affine {
    [
        a[0] * b[0] + a[1] * b[3], a[0] * b[1] + a[1] * b[4], a[0] * b[2] + a[1] * b[5] + a[2],
        a[3] * b[0] + a[4] * b[3], a[3] * b[1] + a[4] * b[4], a[3] * b[2] + a[4] * b[5] + a[5],
    ]
}
/// `Mat3F::transformVec2` (point, with translation).
pub fn affine_point(m: Affine, p: [f32; 2]) -> [f32; 2] {
    [m[0] * p[0] + m[1] * p[1] + m[2], m[3] * p[0] + m[4] * p[1] + m[5]]
}
fn affine_translation(t: [f32; 2]) -> Affine { [1.0, 0.0, t[0], 0.0, 1.0, t[1]] }
fn affine_rotation(angle: f32, c: [f32; 2]) -> Affine {
    let (sin, cos) = angle.sin_cos();
    [cos, -sin, c[0] - c[0] * cos + c[1] * sin, sin, cos, c[1] - c[0] * sin - c[1] * cos]
}
fn affine_scaling(s: [f32; 2], c: [f32; 2]) -> Affine {
    [s[0], 0.0, c[0] - c[0] * s[0], 0.0, s[1], c[1] - c[1] * s[1]]
}
#[derive(Debug, Clone)]
struct Schema {
    states: BTreeMap<String, StateType>,
    part_tags: BTreeMap<String, usize>,
    rotations: BTreeMap<String, usize>,
    transforms: BTreeMap<String, usize>,
    emitters: BTreeMap<String, usize>,
    lights: BTreeMap<String, usize>,
    sounds: BTreeMap<String, usize>,
    effects: BTreeMap<String, usize>,
    parts: BTreeMap<String, PartDef>,
    /// State type names by decreasing `priority` (AnimatedPartSet sort).
    state_order: Vec<String>,
    /// `RotationGroup` angularVelocity / rotationCenter.
    rotation_defs: BTreeMap<String, (f32, [f32; 2])>,
    /// `NetworkedAnimator::m_relativePath`.
    relative_path: String,
    /// `Effect` type and directives by name.
    effect_defs: BTreeMap<String, (String, String)>,
}
#[derive(Debug, Clone)]
pub struct Animator {
    /// `RotationGroup::currentAngle` (master side, approaches the target).
    rotation_angles: BTreeMap<String, f32>,
    schema: Arc<Schema>,
    fields: Arc<Vec<NetState>>,
    states: BTreeMap<String, (usize, f32, u64)>,
    tags: Arc<BTreeMap<usize, BTreeMap<String, String>>>,
    animation_rate: f32,
}
fn sorted(value: Option<&Value>) -> Vec<(String, &Value)> {
    value
        .and_then(Value::as_object)
        .map(|m| {
            let mut v = m
                .iter()
                .map(|(k, v)| (k.clone(), v))
                .collect::<Vec<_>>();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        })
        .unwrap_or_default()
}
fn number(v: &Value, key: &str, default: f32) -> Result<f32> {
    let n = v
        .get(key)
        .map(|v| v.as_f64().context("animator numeric field"))
        .transpose()?
        .unwrap_or(default as f64) as f32;
    if !n.is_finite() {
        bail!("non-finite animator {key}");
    }
    Ok(n)
}
fn flag(v: &Value, key: &str, default: bool) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(default)
}
fn map_store(tags: &BTreeMap<String, String>) -> NetState {
    NetState::Map(
        net::bytes(|w| {
            w.write_vlq_u64(tags.len() as u64);
            for (k, v) in tags {
                w.write_u8(0);
                w.write_string(k);
                w.write_string(v);
            }
        })
        .into(),
    )
}
fn fixed(value: f32, quantum: f32) -> Result<NetState> {
    let mut w = DataWriter::new();
    super::actor_wire::write_fixed(&mut w, value, quantum)?;
    Ok(NetState::scalar(w.into_inner()))
}
fn vec2(v: Option<&Value>) -> Result<[f32; 2]> {
    let Some(v) = v else {
        return Ok([0.0, 0.0]);
    };
    let a = v.as_array().context("animator position must be an array")?;
    if a.len() != 2 {
        bail!("animator position must have two components");
    }
    let mut r = [0.0; 2];
    for i in 0..2 {
        r[i] = a[i].as_f64().context("animator position component")? as f32;
        if !r[i].is_finite() {
            bail!("non-finite animator position");
        }
    }
    Ok(r)
}
fn color(v: Option<&Value>) -> Result<NetState> {
    let mut rgba = [255.0_f32; 4];
    if let Some(v) = v {
        if let Some(a) = v.as_array() {
            if a.len() != 3 && a.len() != 4 {
                bail!("animator color requires 3 or 4 channels");
            }
            for (i, c) in a.iter().enumerate() {
                rgba[i] = c.as_f64().context("color channel")? as f32;
            }
        } else if let Ok(named) = crate::item::object::parse_vanilla_color(v) {
            rgba = named.map(f32::from);
        } else if let Some(s) = v.as_str() {
            let s = s.trim_start_matches('#');
            if !s.is_ascii() || (s.len() != 6 && s.len() != 8) {
                bail!("animator color must be RRGGBB or RRGGBBAA");
            }
            for i in 0..s.len() / 2 {
                rgba[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)? as f32;
            }
        } else {
            bail!("invalid animator color");
        }
    }
    if rgba
        .iter()
        .any(|v| !v.is_finite() || *v < 0.0 || *v > 255.0)
    {
        bail!("invalid animator color channel");
    }
    Ok(NetState::scalar(net::bytes(|w| {
        for c in rgba {
            w.write_f32(c / 255.0);
        }
    })))
}
/// `MathCommon approachAngle`.
fn approach_angle(goal: f32, current: f32, rate: f32) -> f32 {
    use std::f32::consts::PI;
    let pfmod = |a: f32, m: f32| { let r = a % m; if r < 0.0 { r + m } else { r } };
    let diff = pfmod(goal - current + PI, 2.0 * PI) - PI;
    pfmod(current + diff.clamp(-rate.abs(), rate.abs()) + PI, 2.0 * PI) - PI
}
fn poly_json(value: &Value) -> Result<Vec<[f32; 2]>> {
    let points = value.as_array().context("poly must be an array of points")?;
    points.iter().map(|p| vec2(Some(p))).collect()
}
fn transform_poly_json(m: Affine, poly: &[[f32; 2]]) -> Value {
    Value::Array(poly.iter().map(|p| serde_json::json!(affine_point(m, *p))).collect())
}
impl Animator {
    pub fn new(config: &Value, relative_path: &str) -> Result<Self> {
        let mut schema = Schema {
            states: BTreeMap::new(),
            part_tags: BTreeMap::new(),
            rotations: BTreeMap::new(),
            transforms: BTreeMap::new(),
            emitters: BTreeMap::new(),
            lights: BTreeMap::new(),
            sounds: BTreeMap::new(),
            effects: BTreeMap::new(),
            parts: BTreeMap::new(),
            state_order: Vec::new(),
            rotation_defs: BTreeMap::new(),
            relative_path: relative_path.to_owned(),
            effect_defs: BTreeMap::new(),
        };
        let mut fields = vec![
            net::string(""),
            net::float(1.0),
            net::boolean(false),
            net::float(0.0),
            net::float(1.0),
        ];
        let mut tags = BTreeMap::new();
        let mut global = BTreeMap::new();
        for (k, v) in sorted(config.get("globalTagDefaults")) {
            global.insert(
                k,
                v.as_str().context("global tag must be string")?.to_owned(),
            );
        }
        fields.push(map_store(&global));
        tags.insert(5, global);
        for (part, _) in sorted(config.pointer("/animatedParts/parts")) {
            let mut values = BTreeMap::new();
            for (k, v) in sorted(config.get("partTagDefaults").and_then(|v| v.get(&part))) {
                values.insert(k, v.as_str().context("part tag must be string")?.to_owned());
            }
            let i = fields.len();
            schema.part_tags.insert(part, i);
            fields.push(map_store(&values));
            tags.insert(i, values);
        }
        let mut states = BTreeMap::new();
        let mut priorities: Vec<(String, f32)> = Vec::new();
        for (name, v) in sorted(config.pointer("/animatedParts/stateTypes")) {
            let options = sorted(v.get("states"));
            if options.is_empty() {
                bail!("animation state type {name} has no states");
            }
            for (_, s) in &options {
                if number(s, "cycle", 1.0)? <= 0.0 {
                    bail!("animation cycle must be positive");
                }
            }
            let default = v
                .get("default")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&options[0].0);
            let selected = options
                .iter()
                .position(|(s, _)| s == default)
                .context("invalid default animation state")?;
            let field = fields.len();
            fields.push(net::uint(selected as u64 + 1));
            fields.push(net::uint(0));
            schema.states.insert(
                name.clone(),
                StateType {
                    field,
                    states: options.into_iter().map(|(name, state)| (name, state.clone())).collect(),
                    properties: v.get("properties").and_then(Value::as_object).cloned().unwrap_or_default(),
                    enabled: flag(&v, "enabled", true),
                },
            );
            priorities.push((name.clone(), number(&v, "priority", 0.0)?));
            states.insert(name, (selected, 0.0, 0));
        }
        // AnimatedPartSet: state types sorted by decreasing priority.
        priorities.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        schema.state_order = priorities.into_iter().map(|(name, _)| name).collect();
        for (part, v) in sorted(config.pointer("/animatedParts/parts")) {
            let mut def = PartDef {
                properties: v.get("properties").and_then(Value::as_object).cloned().unwrap_or_default(),
                part_states: BTreeMap::new(),
            };
            for (state_type, states_config) in sorted(v.get("partStates")) {
                let entry = def.part_states.entry(state_type).or_default();
                for (state, state_config) in sorted(Some(states_config)) {
                    entry.insert(state, (
                        state_config.get("properties").and_then(Value::as_object).cloned().unwrap_or_default(),
                        state_config.get("frameProperties").and_then(Value::as_object).cloned().unwrap_or_default(),
                    ));
                }
            }
            schema.parts.insert(part, def);
        }
        let mut rotation_angles = BTreeMap::new();
        for (name, v) in sorted(config.get("rotationGroups")) {
            let center = vec2(v.get("rotationCenter"))?;
            schema.rotation_defs.insert(name.clone(), (number(&v, "angularVelocity", 0.0)?, center));
            rotation_angles.insert(name, 0.0);
        }
        for (name, _) in sorted(config.get("transformationGroups")) {
            schema.transforms.insert(name, fields.len());
            for n in [0.0, 0.0, 1.0, 1.0, 0.0, 0.0] {
                fields.push(net::float(n));
            }
        }
        for (name, _) in sorted(config.get("rotationGroups")) {
            schema.rotations.insert(name, fields.len());
            fields.extend([net::float(0.0), net::uint(0)]);
        }
        for (name, v) in sorted(config.get("particleEmitters")) {
            schema.emitters.insert(name, fields.len());
            fields.push(net::float(number(&v, "emissionRate", 1.0)?));
            fields.push(net::uint(
                v.get("burstCount").and_then(Value::as_u64).unwrap_or(1),
            ));
            fields.push(net::uint(
                v.get("randomSelectCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(
                        v.get("particles")
                            .and_then(Value::as_array)
                            .map_or(0, |a| a.len()) as u64,
                    ),
            ));
            let rect = if let Some(r) = v.get("offsetRegion") {
                let a = r.as_array().context("offsetRegion array")?;
                if a.len() != 4 {
                    bail!("offsetRegion needs 4 values");
                }
                let mut r = [0.0; 4];
                for i in 0..4 {
                    r[i] = a[i].as_f64().context("offsetRegion number")? as f32;
                }
                r
            } else {
                [f32::MAX, f32::MAX, -f32::MAX, -f32::MAX]
            };
            fields.push(NetState::scalar(net::bytes(|w| {
                for n in rect {
                    w.write_f32(n);
                }
            })));
            fields.push(net::boolean(flag(&v, "active", false)));
            fields.push(net::uint(0));
        }
        for (name, v) in sorted(config.get("lights")) {
            schema.lights.insert(name, fields.len());
            let pos = vec2(v.get("position"))?;
            fields.extend([
                net::boolean(flag(&v, "active", true)),
                fixed(pos[0], 0.0125)?,
                fixed(pos[1], 0.0125)?,
                color(v.get("color"))?,
                fixed(number(&v, "pointAngle", 0.0)?.to_radians(), 0.01)?,
            ]);
        }
        for (name, v) in sorted(config.get("sounds")) {
            schema.sounds.insert(name, fields.len());
            let pool = if v.is_array() {
                v
            } else {
                v.get("pool").unwrap_or(&Value::Null)
            };
            let mut paths = Vec::new();
            if let Some(a) = pool.as_array() {
                for p in a {
                    paths.push(
                        AssetReference::relative_to(
                            relative_path,
                            p.as_str().context("sound path")?,
                        )?
                        .join(),
                    );
                }
            }
            fields.push(NetState::scalar(net::bytes(|w| {
                w.write_vlq_u64(paths.len() as u64);
                for p in &paths {
                    w.write_string(p);
                }
            })));
            let pos = vec2(v.get("position"))?;
            fields.extend([
                fixed(pos[0], 0.0125)?,
                fixed(pos[1], 0.0125)?,
                net::float(number(&v, "volume", 1.0)?),
                net::float(number(&v, "volumeRampTime", 0.0)?),
                net::float(number(&v, "pitchMultiplier", 1.0)?),
                net::float(number(&v, "pitchMultiplierRampTime", 0.0)?),
                NetState::scalar(net::bytes(|w| w.write_vlq_i64(0))),
                NetState::Signal {
                    sequence: 0,
                    events: Arc::from([]),
                },
            ]);
        }
        for (name, effect) in sorted(config.get("effects")) {
            let text = |key: &str| effect.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
            schema.effect_defs.insert(name.clone(), (text("type"), text("directives")));
            schema.effects.insert(name, fields.len());
            fields.push(net::boolean(false));
        }
        Ok(Self {
            rotation_angles,
            schema: Arc::new(schema),
            fields: Arc::new(fields),
            states,
            tags: Arc::new(tags),
            animation_rate: 1.0,
        })
    }
    pub fn net_state(&self) -> NetState {
        NetState::Group(self.fields.as_ref().clone())
    }
    /// `tick`, telling whether `net_state` may have changed. A shared field
    /// list is copied on its first change, so the pointer tells.
    pub fn tick_changed(&mut self, dt: f32) -> Result<bool> {
        let before = Arc::clone(&self.fields);
        self.tick(dt)?;
        Ok(!Arc::ptr_eq(&before, &self.fields))
    }
    fn put(&mut self, index: usize, value: NetState) {
        if self.fields[index] != value {
            Arc::make_mut(&mut self.fields)[index] = value;
        }
    }
    pub fn set_zoom(&mut self, zoom: f32) -> Result<()> {
        if !zoom.is_finite() || zoom <= 0.0 {
            bail!("invalid animator zoom");
        }
        self.put(1, net::float(zoom));
        Ok(())
    }
    pub fn set_flipped(&mut self, flipped: bool) {
        self.put(2, net::boolean(flipped));
    }
    /// `setFlipped(flipped, relativeCenterLine)`.
    pub fn set_flipped_about(&mut self, flipped: bool, center_line: f32) {
        self.set_flipped(flipped);
        self.put(3, net::float(center_line));
    }
    pub fn set_directives(&mut self, directives: &str) {
        self.put(0, net::string(directives));
    }
    pub fn state(&self, name: &str) -> Result<&str> {
        let s = self
            .schema
            .states
            .get(name)
            .context("unknown animation state type")?;
        Ok(&s.states[self.states[name].0].0)
    }
    pub fn set_state(&mut self, name: &str, state: &str, restart: bool) -> Result<bool> {
        let schema = self
            .schema
            .states
            .get(name)
            .context("unknown animation state type")?;
        let selected = schema
            .states
            .iter()
            .position(|(n, _)| n == state)
            .context("unknown animation state")?;
        let field = schema.field;
        let current = self
            .states
            .get_mut(name)
            .context("missing animation runtime state")?;
        if current.0 == selected && !restart {
            return Ok(false);
        }
        current.0 = selected;
        current.1 = 0.0;
        current.2 = current
            .2
            .checked_add(1)
            .context("animation event counter overflow")?;
        let event = current.2;
        self.put(field, net::uint(selected as u64 + 1));
        self.put(field + 1, net::uint(event));
        Ok(true)
    }
    pub fn set_tag(&mut self, part: Option<&str>, key: &str, value: Option<&str>) -> Result<()> {
        let field = match part {
            // Vanilla `m_partTags[partType]` makes an entry for a part the
            // animation does not define; it is never networked or drawn.
            Some(p) => match self.schema.part_tags.get(p) {
                Some(field) => *field,
                None => return Ok(()),
            },
            None => 5,
        };
        let existing = self.tags.get(&field).context("missing tag map")?;
        if existing.get(key).map(String::as_str) == value {
            return Ok(());
        }
        let map = Arc::make_mut(&mut self.tags)
            .get_mut(&field)
            .context("missing tag map")?;
        if let Some(v) = value {
            map.insert(key.to_owned(), v.to_owned());
        } else {
            map.remove(key);
        }
        let encoded = map_store(map);
        self.put(field, encoded);
        Ok(())
    }
    pub fn tick(&mut self, dt: f32) -> Result<()> {
        if !dt.is_finite() || dt < 0.0 {
            bail!("invalid animation dt");
        }
        let mut transitions = Vec::new();
        for (name, (index, time, _)) in &mut self.states {
            let s = &self.schema.states[name].states[*index].1;
            let cycle = number(s, "cycle", 1.0)?;
            *time += dt * self.animation_rate;
            if *time > cycle {
                match s.get("mode").and_then(Value::as_str).unwrap_or("end") {
                    "loop" => *time %= cycle,
                    "end" => *time = cycle,
                    "transition" => {
                        transitions.push((
                            name.clone(),
                            s.get("transition")
                                .and_then(Value::as_str)
                                .context("missing transition state")?
                                .to_owned(),
                        ));
                    }
                    other => bail!("unknown animation mode {other}"),
                }
            }
        }
        // AnimatedPartSet transitions do not trigger NetworkedAnimator's explicit
        // restarted event; the changed state index still propagates.
        for (name, target) in transitions {
            let s = &self.schema.states[&name];
            let index = s
                .states
                .iter()
                .position(|(n, _)| n == &target)
                .context("unknown transition target")?;
            let field = s.field;
            let current = self.states.get_mut(&name).unwrap();
            current.0 = index;
            current.1 = 0.0;
            self.put(field, net::uint(index as u64 + 1));
        }
        // NetworkedAnimator::update: rotation groups approach their target.
        let schema = self.schema.clone();
        for (name, (angular_velocity, _)) in &schema.rotation_defs {
            let target = self.float_at(schema.rotations[name])?;
            let current = self.rotation_angles.entry(name.clone()).or_insert(0.0);
            *current = if *angular_velocity == 0.0 { target } else { approach_angle(target, *current, angular_velocity * dt) };
        }
        self.apply_active_state_properties()
    }

    fn bool_at(&self, index: usize) -> Result<bool> {
        let NetState::Scalar(data) = &self.fields[index] else { bail!("invalid bool field"); };
        crate::network::protocol::data_stream::DataReader::new(data).read_bool()
    }
    pub fn flipped(&self) -> bool { self.bool_at(2).unwrap_or(false) }
    pub fn flipped_relative_center_line(&self) -> f32 { self.float_at(3).unwrap_or(0.0) }

    /// Current frame of a state type (AnimatedPartSet::freshenActiveState).
    fn active_frame(&self, name: &str) -> Result<usize> {
        let state_type = self.schema.states.get(name).context("unknown animation state type")?;
        let (index, time, _) = *self.states.get(name).context("missing animation runtime state")?;
        let state = &state_type.states[index].1;
        let frames = state.get("frames").and_then(Value::as_i64).unwrap_or(1).max(1);
        let cycle = number(state, "cycle", 1.0)?;
        Ok(((time / cycle * frames as f32) as i64).clamp(0, frames - 1) as usize)
    }

    /// `AnimatedPartSet::activePart(part).properties` (freshenActivePart).
    pub fn active_part_properties(&self, part: &str) -> Result<serde_json::Map<String, Value>> {
        let def = self.schema.parts.get(part).with_context(|| format!("unknown animation part '{part}'"))?;
        let mut properties = def.properties.clone();
        for state_type in &self.schema.state_order {
            if !self.schema.states[state_type].enabled { continue; }
            let Some(part_state_type) = def.part_states.get(state_type) else { continue; };
            let state_name = self.state(state_type)?;
            let Some((state_properties, frame_properties)) = part_state_type.get(state_name) else { continue; };
            let frame = self.active_frame(state_type)?;
            for (k, v) in state_properties { properties.insert(k.clone(), v.clone()); }
            for (k, list) in frame_properties {
                if let Some(value) = list.as_array().and_then(|a| a.get(frame)) { properties.insert(k.clone(), value.clone()); }
            }
            break;
        }
        Ok(properties)
    }

    /// `NetworkedAnimator::groupTransformation`.
    fn group_transformation(&self, groups: &[Value]) -> Result<Affine> {
        let mut m = AFFINE_IDENTITY;
        for group in groups {
            let name = group.as_str().context("transformationGroups entries must be strings")?;
            let i = *self.schema.transforms.get(name).with_context(|| format!("unknown transformation group '{name}'"))?;
            m = affine_mul(self.transform_matrix(i)?, m);
        }
        Ok(m)
    }

    /// `NetworkedAnimator::partTransformation` (anchorPart chains bounded).
    pub fn part_transformation(&self, part: &str) -> Result<Affine> {
        self.part_transformation_depth(part, 0)
    }
    fn part_transformation_depth(&self, part: &str, depth: u32) -> Result<Affine> {
        if depth > 32 { bail!("anchorPart chain too deep at '{part}'"); }
        let properties = self.active_part_properties(part)?;
        let mut m = AFFINE_IDENTITY;
        if let Some(offset) = properties.get("offset").filter(|v| !v.is_null()) {
            m = affine_mul(affine_translation(vec2(Some(offset))?), m);
        }
        if let Some(groups) = properties.get("transformationGroups").and_then(Value::as_array) {
            m = affine_mul(self.group_transformation(groups)?, m);
        }
        if let Some(group) = properties.get("rotationGroup").and_then(Value::as_str) {
            let (_, default_center) = *self.schema.rotation_defs.get(group).with_context(|| format!("unknown rotation group '{group}'"))?;
            let center = match properties.get("rotationCenter") { Some(v) if !v.is_null() => vec2(Some(v))?, _ => default_center };
            let angle = self.rotation_angles.get(group).copied().unwrap_or(0.0);
            m = affine_mul(affine_rotation(angle, center), m);
        }
        if let Some(anchor) = properties.get("anchorPart").and_then(Value::as_str) {
            m = affine_mul(self.part_transformation_depth(anchor, depth + 1)?, m);
        }
        Ok(m)
    }

    /// `NetworkedAnimator::drawables()` (position zero), sorted by zLevel.
    /// A "flash" effect only tints during the second half of its timer,
    /// which the server does not run: it is treated as not showing.
    pub fn drawables(&self, assets: &crate::assets::AssetDatabase) -> Result<Vec<ImageDrawable>> {
        let NetState::Scalar(directives) = &self.fields[0] else { bail!("invalid directives field"); };
        let mut base_directives = String::from("?");
        base_directives.push_str(&crate::network::protocol::data_stream::DataReader::new(directives).read_string()?);
        for (name, field) in &self.schema.effects {
            if !self.bool_at(*field)? { continue; }
            match self.schema.effect_defs.get(name).map(|(kind, text)| (kind.as_str(), text)) {
                Some(("directive", text)) => { base_directives.push('?'); base_directives.push_str(text); }
                Some(("flash", _)) => {}
                _ => bail!("No such NetworkedAnimator effect type for '{name}'"),
            }
        }
        let flipped = self.flipped();
        let global = self.global_transformation()?;
        let mut drawables = Vec::new();
        for (part, def) in &self.schema.parts {
            let properties = self.active_part_properties(part)?;
            let text = |key: &str| properties.get(key).and_then(Value::as_str);
            let flag = |key: &str, default: bool| properties.get(key).and_then(Value::as_bool).unwrap_or(default);
            let z = |key: &str| properties.get(key).and_then(Value::as_f64);
            let z_level = if flipped { z("flippedZLevel").or(z("zLevel")) } else { z("zLevel") }.unwrap_or(0.0) as f32;
            let mut processing = base_directives.clone();
            if let Some(extra) = text("processingDirectives") { processing.push('?'); processing.push_str(extra); }
            // The part's active state: first enabled state type it reacts to.
            let mut frame = None;
            for state_type in &self.schema.state_order {
                if !self.schema.states[state_type].enabled || !def.part_states.contains_key(state_type) { continue; }
                if !def.part_states[state_type].contains_key(self.state(state_type)?) { continue; }
                frame = Some(self.active_frame(state_type)?);
                if let Some(extra) = self.active_state_properties(state_type)?.get("processingDirectives").and_then(Value::as_str) {
                    processing.push('?');
                    processing.push_str(extra);
                }
                break;
            }
            let part_tags = self.schema.part_tags.get(part).and_then(|field| self.tags.get(field));
            let global_tags = self.tags.get(&5);
            let image = lookup_tags(text("image").unwrap_or(""), |tag| match (tag, frame) {
                ("frame", Some(frame)) => (frame + 1).to_string(),
                ("frameIndex", Some(frame)) => frame.to_string(),
                // Vanilla quirk: `frame` without an active state never
                // reaches the tag maps.
                ("frame" | "frameIndex", None) => "default".to_owned(),
                _ => part_tags.and_then(|tags| tags.get(tag)).or_else(|| global_tags.and_then(|tags| tags.get(tag)))
                    .cloned().unwrap_or_else(|| "default".to_owned()),
            });
            if image.is_empty() || image.starts_with(':') || image.starts_with('?') { continue; }
            let image = AssetReference::relative_to(&self.schema.relative_path, &image)?.join() + &processing;
            let mut drawable = ImageDrawable::make(assets, image, 1.0 / 8.0, flag("centered", true), [0.0, 0.0])?;
            drawable.transform(self.part_transformation(part)?);
            drawable.transform(global);
            drawable.fullbright = flag("fullbright", false);
            drawables.push((drawable, z_level));
        }
        drawables.sort_by(|a, b| a.1.total_cmp(&b.1));
        Ok(drawables.into_iter().map(|(drawable, _)| drawable).collect())
    }

    /// `NetworkedAnimator::globalTransformation`.
    pub fn global_transformation(&self) -> Result<Affine> {
        let zoom = self.float_at(1)?;
        let mut m = affine_scaling([zoom, zoom], [0.0, 0.0]);
        if self.flipped() {
            m = affine_mul(affine_scaling([-1.0, 1.0], [self.flipped_relative_center_line(), 0.0]), m);
        }
        Ok(m)
    }
    /// `NetworkedAnimator::finalPartTransformation`.
    pub fn final_part_transformation(&self, part: &str) -> Result<Affine> {
        Ok(affine_mul(self.global_transformation()?, self.part_transformation(part)?))
    }

    /// `NetworkedAnimator::update` forEachActiveState: the active state's
    /// properties (state type, state, current frame) switch lights and
    /// particle emitters (`lightsOn/Off`, `particleEmittersOn/Off`). Sounds
    /// in the same pass are client-only (dynamic target).
    /// `AnimatedPartSet::freshenActiveState` property merge for one state type.
    fn active_state_properties(&self, name: &str) -> Result<serde_json::Map<String, Value>> {
        let state_type = self.schema.states.get(name).context("unknown animation state type")?;
        let (index, time, _) = *self.states.get(name).context("missing animation runtime state")?;
        let state = &state_type.states[index].1;
        let mut properties = state_type.properties.clone();
        if let Some(own) = state.get("properties").and_then(Value::as_object) {
            for (k, v) in own { properties.insert(k.clone(), v.clone()); }
        }
        let frames = state.get("frames").and_then(Value::as_i64).unwrap_or(1).max(1);
        let cycle = number(state, "cycle", 1.0)?;
        let frame = ((time / cycle * frames as f32) as i64).clamp(0, frames - 1) as usize;
        if let Some(frame_properties) = state.get("frameProperties").and_then(Value::as_object) {
            for (k, list) in frame_properties {
                if let Some(value) = list.as_array().and_then(|a| a.get(frame)) {
                    properties.insert(k.clone(), value.clone());
                }
            }
        }
        Ok(properties)
    }

    fn apply_active_state_properties(&mut self) -> Result<()> {
        let mut switches: Vec<(usize, bool)> = Vec::new();
        let names: Vec<String> = self.states.keys().cloned().collect();
        for name in &names {
            let properties = self.active_state_properties(name)?;
            let mut collect = |key: &str, active: bool, table: &BTreeMap<String, usize>, offset: usize| -> Result<()> {
                if let Some(list) = properties.get(key).and_then(Value::as_array) {
                    for entry in list {
                        let target = entry.as_str().with_context(|| format!("{key} entries must be strings"))?;
                        let field = *table.get(target).with_context(|| format!("{key}: unknown '{target}'"))?;
                        switches.push((field + offset, active));
                    }
                }
                Ok(())
            };
            collect("lightsOn", true, &self.schema.lights, 0)?;
            collect("lightsOff", false, &self.schema.lights, 0)?;
            collect("particleEmittersOn", true, &self.schema.emitters, 4)?;
            collect("particleEmittersOff", false, &self.schema.emitters, 4)?;
        }
        for (field, active) in switches { self.put(field, net::boolean(active)); }
        Ok(())
    }
    fn float_at(&self, index: usize) -> Result<f32> {
        let NetState::Scalar(data) = &self.fields[index] else { bail!("invalid float field"); };
        crate::network::protocol::data_stream::DataReader::new(data).read_f32()
    }
    /// TransformationGroup::affineTransform as [a, b, tx, c, d, ty].
    fn transform_matrix(&self, i: usize) -> Result<[f32; 6]> {
        let (tx, ty, sx, sy, hx, hy) = (self.float_at(i)?, self.float_at(i + 1)?, self.float_at(i + 2)?,
            self.float_at(i + 3)?, self.float_at(i + 4)?, self.float_at(i + 5)?);
        Ok([sx * hx.cos(), sx * hx.sin(), tx, sy * hy.sin(), sy * hy.cos(), ty])
    }
    fn event(&mut self, index: usize) -> Result<()> {
        let NetState::Scalar(data) = &self.fields[index] else {
            bail!("invalid event field");
        };
        let mut reader = crate::network::protocol::data_stream::DataReader::new(data);
        let value = reader
            .read_vlq_u64()?
            .checked_add(1)
            .context("event counter overflow")?;
        self.put(index, net::uint(value));
        Ok(())
    }
    fn sound_signal(&mut self, index: usize, signal: i32) -> Result<()> {
        let NetState::Signal { sequence, events } = &self.fields[index] else {
            bail!("invalid sound signal field");
        };
        let sequence = sequence.checked_add(1).context("signal counter overflow")?;
        let mut events = events.to_vec();
        if events.len() == 32 {
            events.remove(0);
        }
        events.push((sequence, signal));
        self.put(
            index,
            NetState::Signal {
                sequence,
                events: events.into(),
            },
        );
        Ok(())
    }
    pub fn callback(&mut self, name: &str, args: &[Value]) -> Result<Value> {
        let text = |i: usize| {
            args.get(i)
                .and_then(Value::as_str)
                .context("animator string argument")
        };
        let num = |i: usize| -> Result<f32> {
            let v = args
                .get(i)
                .and_then(Value::as_f64)
                .context("animator number argument")? as f32;
            if !v.is_finite() {
                bail!("non-finite animator argument");
            }
            Ok(v)
        };
        match name {
            "setAnimationState" => {
                return Ok(Value::Bool(self.set_state(
                    text(0)?,
                    text(1)?,
                    args.get(2).and_then(Value::as_bool).unwrap_or(false),
                )?));
            }
            "animationState" => return Ok(Value::String(self.state(text(0)?)?.to_owned())),
            // Maybe<String> arguments: the Lua string conversion also accepts
            // numbers (gun.lua: setPartTag("muzzleFlash", "variant", math.random(1, 3))).
            "setGlobalTag" => self.set_tag(None, text(0)?, Some(&*lua_string_arg(args.get(1)).context("setGlobalTag needs a value")?))?,
            "setPartTag" => self.set_tag(
                Some(text(0)?),
                text(1)?,
                lua_string_arg(args.get(2)).as_deref(),
            )?,
            // setFlipped(flipped, relativeCenterLine = 0).
            "setFlipped" => {
                // Lua's truth: nothing is false.
                let center = match args.get(1) { None | Some(Value::Null) => 0.0, Some(_) => num(1)? };
                self.set_flipped_about(!matches!(args.first(), None | Some(Value::Null | Value::Bool(false))), center);
            }
            "setZoom" => self.set_zoom(num(0)?)?,
            "setProcessingDirectives" => self.set_directives(text(0)?),
            "setAnimationRate" => {
                self.animation_rate = num(0)?;
                self.put(4, net::float(self.animation_rate));
            }
            "setParticleEmitterActive" => {
                let i = *self
                    .schema
                    .emitters
                    .get(text(0)?)
                    .context("unknown particle emitter")?;
                self.put(
                    i + 4,
                    net::boolean(
                        args.get(1)
                            .and_then(Value::as_bool)
                            .context("emitter active bool")?,
                    ),
                );
            }
            "setParticleEmitterEmissionRate" => {
                let i = *self
                    .schema
                    .emitters
                    .get(text(0)?)
                    .context("unknown particle emitter")?;
                self.put(i, net::float(num(1)?));
            }
            "burstParticleEmitter" => {
                let i = *self
                    .schema
                    .emitters
                    .get(text(0)?)
                    .context("unknown particle emitter")?;
                self.event(i + 5)?;
            }
            "rotateGroup" => {
                let i = *self
                    .schema
                    .rotations
                    .get(text(0)?)
                    .context("unknown rotation group")?;
                let target = num(1)?;
                self.put(i, net::float(target));
                if args.get(2).and_then(Value::as_bool).unwrap_or(false) {
                    // RotationGroup::currentAngle = targetAngle on immediate.
                    self.rotation_angles.insert(text(0)?.to_owned(), target);
                    self.event(i + 1)?;
                }
            }
            "playSound" => {
                let i = *self.schema.sounds.get(text(0)?).context("unknown sound")?;
                let loops = args.get(1).and_then(Value::as_i64).unwrap_or(0);
                self.put(
                    i + 7,
                    NetState::scalar(net::bytes(|w| w.write_vlq_i64(loops))),
                );
                self.sound_signal(i + 8, 0)?;
            }
            // NetworkedAnimator::setSoundPool (paths as given).
            "setSoundPool" => {
                let i = *self.schema.sounds.get(text(0)?).context("unknown sound")?;
                let pool: Vec<String> = args.get(1).and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
                self.put(i, NetState::scalar(net::bytes(|w| {
                    w.write_vlq_u64(pool.len() as u64);
                    for p in &pool { w.write_string(p); }
                })));
            }
            "stopAllSounds" => {
                let i = *self.schema.sounds.get(text(0)?).context("unknown sound")?;
                self.put(
                    i + 4,
                    net::float(if args.len() > 1 { num(1)? } else { 0.0 }),
                );
                self.sound_signal(i + 8, 1)?;
            }
            "setEffectEnabled" | "setEffectActive" => {
                let i = *self.schema.effects.get(text(0)?).context("unknown effect")?;
                self.put(i, net::boolean(args.get(1).and_then(Value::as_bool).context("effect enabled bool")?));
            }
            "setLightActive" => {
                let i = *self.schema.lights.get(text(0)?).context("unknown light")?;
                self.put(
                    i,
                    net::boolean(
                        args.get(1)
                            .and_then(Value::as_bool)
                            .context("light active bool")?,
                    ),
                );
            }
            "setLightColor" => {
                let i = *self.schema.lights.get(text(0)?).context("unknown light")?;
                self.put(i + 3, color(args.get(1))?);
            }
            "setSoundVolume" | "setSoundPitch" => {
                let i = *self.schema.sounds.get(text(0)?).context("unknown sound")?
                    + if name == "setSoundVolume" { 3 } else { 5 };
                self.put(i, net::float(num(1)?));
                self.put(
                    i + 1,
                    net::float(if args.len() > 2 { num(2)? } else { 0.0 }),
                );
            }
            // NetworkedAnimator translate/rotate/scale/transformTransformationGroup:
            // group = M * group (affine), stored decomposed as 6 floats.
            "translateTransformationGroup" | "rotateTransformationGroup"
            | "scaleTransformationGroup" | "transformTransformationGroup" => {
                let i = *self.schema.transforms.get(text(0)?).context("unknown transformation group")?;
                let vec = |index: usize| -> Result<[f32; 2]> {
                    let a = args.get(index).and_then(Value::as_array).context("vector argument")?;
                    let n = |k: usize| a.get(k).and_then(Value::as_f64).map(|v| v as f32).context("vector component");
                    Ok([n(0)?, n(1)?])
                };
                let center = |index: usize| -> Result<[f32; 2]> {
                    match args.get(index) { None | Some(Value::Null) => Ok([0.0, 0.0]), Some(_) => vec(index) }
                };
                let about = |m: [f32; 6], c: [f32; 2]| -> [f32; 6] {
                    // translation(c) * m * translation(-c)
                    [m[0], m[1], m[2] - m[0] * c[0] - m[1] * c[1] + c[0],
                     m[3], m[4], m[5] - m[3] * c[0] - m[4] * c[1] + c[1]]
                };
                let m = match name {
                    "translateTransformationGroup" => { let t = vec(1)?; [1.0, 0.0, t[0], 0.0, 1.0, t[1]] }
                    "rotateTransformationGroup" => {
                        let (sin, cos) = num(1)?.sin_cos();
                        about([cos, -sin, 0.0, sin, cos, 0.0], center(2)?)
                    }
                    "scaleTransformationGroup" => {
                        let scale = match args.get(1) {
                            Some(Value::Number(n)) => { let v = n.as_f64().unwrap_or(1.0) as f32; [v, v] }
                            _ => vec(1)?,
                        };
                        about([scale[0], 0.0, 0.0, 0.0, scale[1], 0.0], center(2)?)
                    }
                    _ => [num(1)?, num(2)?, num(5)?, num(3)?, num(4)?, num(6)?],
                };
                let g = self.transform_matrix(i)?;
                let r = [
                    m[0] * g[0] + m[1] * g[3], m[0] * g[1] + m[1] * g[4], m[0] * g[2] + m[1] * g[5] + m[2],
                    m[3] * g[0] + m[4] * g[3], m[3] * g[1] + m[4] * g[4], m[3] * g[2] + m[4] * g[5] + m[5],
                ];
                // TransformationGroup::setAffineTransform.
                let values = [
                    r[2], r[5],
                    (r[0] * r[0] + r[1] * r[1]).sqrt(), (r[3] * r[3] + r[4] * r[4]).sqrt(),
                    r[1].atan2(r[0]), r[3].atan2(r[4]),
                ];
                for (n, v) in values.into_iter().enumerate() { self.put(i + n, net::float(v)); }
            }
            "resetTransformationGroup" => {
                let i = *self
                    .schema
                    .transforms
                    .get(text(0)?)
                    .context("unknown transformation group")?;
                for (n, v) in [0.0, 0.0, 1.0, 1.0, 0.0, 0.0].into_iter().enumerate() {
                    self.put(i + n, net::float(v));
                }
            }
            "hasSound" => return Ok(Value::Bool(self.schema.sounds.contains_key(text(0)?))),
            "hasRotationGroup" => return Ok(Value::Bool(self.schema.rotations.contains_key(text(0)?))),
            "currentRotationAngle" => {
                let group = text(0)?;
                if !self.schema.rotations.contains_key(group) { bail!("unknown rotation group"); }
                return Ok(serde_json::json!(self.rotation_angles.get(group).copied().unwrap_or(0.0)));
            }
            // NetworkedAnimator::partProperty / partPoint / partPoly.
            "partProperty" => {
                return Ok(self.active_part_properties(text(0)?)?.get(text(1)?).cloned().unwrap_or(Value::Null));
            }
            "partPoint" => {
                let part = text(0)?;
                let Some(property) = self.active_part_properties(part)?.get(text(1)?).cloned().filter(|v| !v.is_null()) else {
                    return Ok(Value::Null);
                };
                let p = affine_point(self.final_part_transformation(part)?, vec2(Some(&property))?);
                return Ok(serde_json::json!(p));
            }
            "partPoly" => {
                let part = text(0)?;
                let Some(property) = self.active_part_properties(part)?.get(text(1)?).cloned().filter(|v| !v.is_null()) else {
                    return Ok(Value::Null);
                };
                let m = self.final_part_transformation(part)?;
                // NetworkedAnimator::partPoly: jsonToPolyF (fixInsideOutPoly).
                let poly = crate::entity::physics::PolyF::from_json(&property, "partPoly")?.vertexes;
                return Ok(transform_poly_json(m, &poly));
            }
            // LuaBindings transformPoint / transformPoly use partTransformation.
            "transformPoint" => {
                let m = self.part_transformation(text(1)?)?;
                return Ok(serde_json::json!(affine_point(m, vec2(args.first())?)));
            }
            "transformPoly" => {
                let m = self.part_transformation(text(1)?)?;
                let poly = poly_json(args.first().context("transformPoly requires a poly")?)?;
                return Ok(transform_poly_json(m, &poly));
            }
            "hasTransformationGroup" => {
                return Ok(Value::Bool(self.schema.transforms.contains_key(text(0)?)))
            }
            // NetworkedAnimator::animationStateProperty: ActiveStateInformation
            // properties (state type, state, current frame).
            "animationStateProperty" => {
                let state_type = text(0)?;
                let key = text(1)?;
                let properties = self.active_state_properties(state_type)?;
                return Ok(properties.get(key).cloned().unwrap_or(Value::Null));
            }
            "setLightPosition" => {
                let i = *self.schema.lights.get(text(0)?).context("unknown light")?;
                let position = vec2(args.get(1))?;
                self.put(i + 1, fixed(position[0], 0.0125)?);
                self.put(i + 2, fixed(position[1], 0.0125)?);
            }
            "setLightPointAngle" => {
                let i = *self.schema.lights.get(text(0)?).context("unknown light")?;
                self.put(i + 4, fixed(num(1)?.to_radians(), 0.01)?);
            }
            "setSoundPosition" => {
                let i = *self.schema.sounds.get(text(0)?).context("unknown sound")?;
                let position = vec2(args.get(1))?;
                self.put(i + 1, fixed(position[0], 0.0125)?);
                self.put(i + 2, fixed(position[1], 0.0125)?);
            }
            "setParticleEmitterBurstCount" => {
                let i = *self.schema.emitters.get(text(0)?).context("unknown particle emitter")?;
                // An `unsigned`: a negative count wraps around.
                let count = args.get(1).and_then(|count| count.as_u64().or_else(|| count.as_i64().map(|count| count as u64))).context("burst count")?;
                self.put(i + 1, net::uint(u64::from(count as u32)));
            }
            "setParticleEmitterOffsetRegion" => {
                let i = *self.schema.emitters.get(text(0)?).context("unknown particle emitter")?;
                let region = args.get(1).and_then(Value::as_array).context("offset region array")?;
                if region.len() != 4 { bail!("offset region needs 4 values"); }
                let mut values = [0.0f32; 4];
                for (n, value) in region.iter().enumerate() {
                    values[n] = value.as_f64().context("offset region number")? as f32;
                }
                self.put(i + 3, NetState::scalar(net::bytes(|w| {
                    for value in values { w.write_f32(value); }
                })));
            }
            _ => bail!("animator callback {name} is not implemented"),
        }
        Ok(Value::Null)
    }

    /// `NetworkedAnimator::finishAnimations`: jump every state type to the
    /// end of its current animation, following `transition` chains (bounded,
    /// as a cyclic chain would never finish).
    pub fn finish_animations(&mut self) -> Result<()> {
        let names = self.states.keys().cloned().collect::<Vec<_>>();
        for name in names {
            for _ in 0..64 {
                let schema = &self.schema.states[&name];
                let (index, _, _) = self.states[&name];
                let state = &schema.states[index].1;
                let cycle = number(state, "cycle", 1.0)?;
                let mode = state.get("mode").and_then(Value::as_str).unwrap_or("end");
                if mode != "transition" {
                    if let Some(current) = self.states.get_mut(&name) {
                        current.1 = if mode == "end" { cycle } else { current.1 };
                    }
                    break;
                }
                let target = state.get("transition").and_then(Value::as_str)
                    .context("missing transition state")?;
                let target_index = schema.states.iter().position(|(n, _)| n == target)
                    .context("unknown transition target")?;
                let field = schema.field;
                if let Some(current) = self.states.get_mut(&name) {
                    current.0 = target_index;
                    current.1 = 0.0;
                }
                self.put(field, net::uint(target_index as u64 + 1));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn part_geometry_follows_vanilla_part_transformation() {
        let mut a = Animator::new(&json!({
            "animatedParts":{
                "stateTypes":{"body":{"default":"idle","states":{"idle":{},"attack":{}}}},
                "parts":{
                    "body":{"properties":{"offset":[1,0],"transformationGroups":["body"]},
                        "partStates":{"body":{"attack":{"properties":{"damageArea":[[0,0],[1,0],[1,1]]}}}}},
                    "arm":{"properties":{"anchorPart":"body","rotationGroup":"arm","offset":[0,1],"tip":[1,0]}}
                }},
            "transformationGroups":{"body":{}},"rotationGroups":{"arm":{"angularVelocity":0}}
        }),"/t/m.animation").unwrap();
        let close = |v: &Value, x: f32, y: f32| {
            let p = v.as_array().unwrap();
            assert!((p[0].as_f64().unwrap() as f32 - x).abs() < 1e-4 && (p[1].as_f64().unwrap() as f32 - y).abs() < 1e-4, "{v}");
        };
        a.callback("translateTransformationGroup", &[json!("body"), json!([0, 2])]).unwrap();
        a.callback("rotateGroup", &[json!("arm"), json!(std::f32::consts::FRAC_PI_2), json!(true)]).unwrap();
        // arm tip (1,0): offset -> (1,1), rotate 90deg -> (-1,1), anchor body: +(1,0) +(0,2).
        close(&a.callback("partPoint", &[json!("arm"), json!("tip")]).unwrap(), 0.0, 3.0);
        assert!(a.callback("partPoly", &[json!("body"), json!("damageArea")]).unwrap().is_null());
        a.set_state("body", "attack", false).unwrap();
        let poly = a.callback("partPoly", &[json!("body"), json!("damageArea")]).unwrap();
        close(&poly[1], 2.0, 2.0);
        a.callback("setFlipped", &[json!(true), json!(0.5)]).unwrap();
        close(&a.callback("partPoint", &[json!("arm"), json!("tip")]).unwrap(), 1.0, 3.0);
        // transformPoint ignores the global (flip) transformation.
        close(&a.callback("transformPoint", &[json!([1, 0]), json!("arm")]).unwrap(), 0.0, 3.0);
    }
    fn sample() -> Animator {
        Animator::new(&json!({
            "animatedParts":{"parts":{"body":{}},"stateTypes":{"movement":{"default":"idle","states":{"idle":{"mode":"loop"},"walk":{"mode":"loop"}}}}},
            "transformationGroups":{"body":{}},"rotationGroups":{"head":{}},
            "particleEmitters":{"dust":{"emissionRate":2,"burstCount":3,"particles":[{}]}},
            "lights":{"glow":{"position":[1,-1],"color":[255,127.5,0,255]}},
            "sounds":{"chirp":["chirp.ogg"]},"effects":{"flash":{}}
        }),"/test/creature.animation").unwrap()
    }
    #[test]
    fn complete_animator_matches_archived_vanilla_fixture() {
        assert_eq!(
            sample().net_state().store(),
            include_bytes!("../../tests/fixtures/animator-initial-747.bin")
        );
    }
    #[test]
    fn repeated_sounds_delta_once_and_never_enter_full_state() {
        let mut animator = sample();
        let initial = animator.net_state();
        animator.callback("playSound", &[json!("chirp")]).unwrap();
        let first = animator.net_state();
        assert_eq!(first.store(), initial.store());
        assert!(first.top_delta(&initial).is_some());
        assert!(first.top_delta(&first).is_none());
        animator.callback("playSound", &[json!("chirp")]).unwrap();
        let second = animator.net_state();
        assert_eq!(second.top_delta(&first), first.top_delta(&initial));
        assert_eq!(second.store(), initial.store());
    }
    #[test]
    fn restarts_are_replicated_even_when_state_name_is_unchanged() {
        let mut animator = sample();
        let before = animator.net_state();
        assert!(!animator.set_state("movement", "idle", false).unwrap());
        assert_eq!(before, animator.net_state());
        assert!(animator.set_state("movement", "idle", true).unwrap());
        assert!(animator.net_state().top_delta(&before).is_some());
    }
    #[test]
    fn malformed_unicode_color_is_an_error_not_a_panic() {
        assert!(color(Some(&json!("aéfff"))).is_err());
    }
    /// String::lookupTags and Drawable::transform / scale / toJson.
    #[test]
    fn portrait_drawable_math_matches_vanilla() {
        let image = lookup_tags("/monsters/<partImage>:<state>.<frame>", |tag| match tag {
            "partImage" => "body.png".to_owned(),
            "frame" => "3".to_owned(),
            _ => "default".to_owned(),
        });
        assert_eq!(image, "/monsters/body.png:default.3");
        assert_eq!(lookup_tags("a<b", |_| unreachable!()), "a<b");
        // makeImage(centered 16x8, pixelSize 1/8), then a part transform
        // (flip + translation) and scaleAll(TilePixels).
        let mut drawable = ImageDrawable { image, transformation: affine_translation([-8.0, -4.0]).map(|v| v / 8.0), position: [0.0, 0.0], fullbright: false };
        drawable.transform([-1.0, 0.0, 2.0, 0.0, 1.0, 0.5]);
        assert_eq!(drawable.transformation, [-0.125, 0.0, 1.0, 0.0, 0.125, -0.5]);
        assert_eq!(drawable.position, [2.0, 0.5]);
        drawable.scale(8.0);
        assert_eq!(drawable.to_json(), serde_json::json!({
            "image": "/monsters/body.png:default.3",
            "transformation": [[-1.0, 0.0, 8.0], [0.0, 1.0, -4.0], [0.0, 0.0, 1.0]],
            "position": [16.0, 4.0], "color": [255, 255, 255], "fullbright": false,
        }));
    }
    #[test]
    fn animator_clones_share_tags_until_a_real_change() {
        let mut animator = sample();
        animator.set_tag(None, "fixture", Some("same")).unwrap();
        let snapshot = animator.clone();
        animator.set_tag(None, "fixture", Some("same")).unwrap();
        assert!(Arc::ptr_eq(&animator.tags, &snapshot.tags));
        assert!(Arc::ptr_eq(&animator.fields, &snapshot.fields));
        animator.set_tag(None, "fixture", Some("changed")).unwrap();
        assert!(!Arc::ptr_eq(&animator.tags, &snapshot.tags));
        assert_eq!(snapshot.tags[&5]["fixture"], "same");
    }
}

/// Vanilla `String::lookupTags`: every `<tag>` is replaced by `lookup(tag)`.
pub fn lookup_tags(text: &str, lookup: impl Fn(&str) -> String) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(begin) = rest.find('<') {
        let Some(length) = rest[begin + 1..].find('>') else { break };
        output.push_str(&rest[..begin]);
        output.push_str(&lookup(&rest[begin + 1..begin + 1 + length]));
        rest = &rest[begin + length + 2..];
    }
    output.push_str(rest);
    output
}

/// Vanilla image `Drawable` (white, as portraits produce it).
#[derive(Debug, Clone, PartialEq)]
pub struct ImageDrawable {
    pub image: String,
    pub transformation: Affine,
    pub position: [f32; 2],
    pub fullbright: bool,
}

impl ImageDrawable {
    /// `Drawable::makeImage(image, pixelSize, centered, position)`.
    pub fn make(assets: &crate::assets::AssetDatabase, image: String, pixel_size: f32, centered: bool, position: [f32; 2]) -> Result<Self> {
        let mut transformation = AFFINE_IDENTITY;
        if centered {
            let [width, height] = crate::assets::image_metadata::image_size(assets, &image)?;
            transformation = affine_translation([-(width as f32) / 2.0, -(height as f32) / 2.0]);
        }
        Ok(Self { image, transformation: transformation.map(|value| value * pixel_size), position, fullbright: false })
    }

    /// `Drawable::transform`: the linear part goes to the image, the
    /// position is transformed as a point.
    pub fn transform(&mut self, m: Affine) {
        let linear = [m[0], m[1], 0.0, m[3], m[4], 0.0];
        self.transformation = affine_mul(linear, self.transformation);
        self.position = affine_point(m, self.position);
    }

    /// `Drawable::scale(scaling)` about the origin.
    pub fn scale(&mut self, scaling: f32) {
        self.transformation = self.transformation.map(|value| value * scaling);
        self.position = [self.position[0] * scaling, self.position[1] * scaling];
    }

    /// `Drawable::boundBoxAll`: [xMin, yMin, xMax, yMax] of the images, or of
    /// their visible pixels with `crop`. None when there is nothing to see.
    pub fn bound_box_all(assets: &crate::assets::AssetDatabase, drawables: &[Self], crop: bool) -> Result<Option<[f32; 4]>> {
        use crate::assets::image_metadata::{image_size, non_empty_region};
        let mut bounds: Option<[f32; 4]> = None;
        for drawable in drawables {
            let [x0, y0, x1, y1] = if crop { non_empty_region(assets, &drawable.image)? } else {
                let [width, height] = image_size(assets, &drawable.image)?;
                [0, 0, width, height]
            };
            if x0 > x1 || y0 > y1 { continue; }
            for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
                let p = affine_point(drawable.transformation, [x as f32, y as f32]);
                let p = [p[0] + drawable.position[0], p[1] + drawable.position[1]];
                let b = bounds.unwrap_or([p[0], p[1], p[0], p[1]]);
                bounds = Some([b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]);
            }
        }
        Ok(bounds)
    }

    /// `Drawable::toJson`.
    pub fn to_json(&self) -> Value {
        let m = self.transformation;
        serde_json::json!({
            "image": self.image,
            "transformation": [[m[0], m[1], m[2]], [m[3], m[4], m[5]], [0.0, 0.0, 1.0]],
            "position": self.position,
            "color": [255, 255, 255],
            "fullbright": self.fullbright,
        })
    }
}


/// A `Maybe<String>` Lua argument: strings as is, numbers as Lua prints them
/// (integers without a fraction, `1` not `1.0`), anything else none.
fn lua_string_arg(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(match (number.as_i64(), number.as_f64()) {
            (Some(integer), _) => integer.to_string(),
            (None, Some(float)) if float.fract() == 0.0 && float.abs() < 1e15 => format!("{float:.1}"),
            (None, Some(float)) => float.to_string(),
            _ => number.to_string(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod lua_string_arg_tests {
    use super::*;
    #[test]
    fn numbers_become_lua_strings() {
        assert_eq!(lua_string_arg(Some(&serde_json::json!(2))).as_deref(), Some("2"));
        assert_eq!(lua_string_arg(Some(&serde_json::json!("a"))).as_deref(), Some("a"));
        assert_eq!(lua_string_arg(Some(&serde_json::json!(1.5))).as_deref(), Some("1.5"));
        assert_eq!(lua_string_arg(None), None);
    }
}
