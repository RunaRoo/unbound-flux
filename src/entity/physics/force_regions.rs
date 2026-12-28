//! `ForceRegions`: PhysicsForceRegion JSON parsing and DataStream
//! encoding (`List<PhysicsForceRegion>` NetElements of Monsters,
//! Projectiles and Vehicles). Applying the forces to bodies is
//! `MovementController::updateForceRegions` (parsed regions published per
//! World tick on the owner thread, see `set_world_force_regions`).

use super::poly::{PolyF, RectF, v2_from_json};
use crate::network::protocol::data_stream::DataWriter;
use anyhow::{Context, Result, bail};
use serde_json::Value as JsonValue;

fn opt_f32(o: &JsonValue, key: &str) -> Result<Option<f32>> {
    match o.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => Ok(Some(v.as_f64().with_context(|| format!("force region '{key}' must be a number"))? as f32)),
    }
}
fn req_f32(o: &JsonValue, key: &str) -> Result<f32> { opt_f32(o, key)?.with_context(|| format!("force region requires '{key}'")) }

fn region(o: &JsonValue) -> Result<PolyF> {
    if let Some(poly) = o.get("polyRegion") { return PolyF::from_json(poly, "polyRegion"); }
    let r = o.get("rectRegion").and_then(JsonValue::as_array).context("force region requires polyRegion or rectRegion")?;
    let n = |i: usize| r.get(i).and_then(JsonValue::as_f64).map(|v| v as f32).context("rectRegion number");
    Ok(PolyF::from_rect(&RectF::new(n(0)?, n(1)?, n(2)?, n(3)?)))
}

fn write_poly(w: &mut DataWriter, p: &PolyF) {
    w.write_vlq_u64(p.vertexes.len() as u64);
    for v in &p.vertexes { w.write_f32(v[0]); w.write_f32(v[1]); }
}
fn write_opt(w: &mut DataWriter, v: Option<f32>) {
    w.write_bool(v.is_some());
    if let Some(v) = v { w.write_f32(v); }
}

/// `jsonToPhysicsCategoryFilter` + DataStream (enum as 32-bit int, StringSet).
fn write_filter(w: &mut DataWriter, o: &JsonValue) -> Result<()> {
    let whitelist = o.get("categoryWhitelist");
    let blacklist = o.get("categoryBlacklist");
    if whitelist.is_some() && blacklist.is_some() { bail!("Cannot specify both a physics category whitelist and blacklist"); }
    let (kind, list) = match (whitelist, blacklist) {
        (Some(l), _) => (0u32, Some(l)),
        (_, Some(l)) => (1u32, Some(l)),
        _ => (1u32, None),
    };
    let mut names: Vec<String> = list.and_then(JsonValue::as_array).map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    names.sort();
    names.dedup();
    w.write_u32(kind);
    w.write_vlq_u64(names.len() as u64);
    for n in &names { w.write_string(n); }
    Ok(())
}

/// Encode a JSON list of force regions (`jsonToPhysicsForceRegion`) as the
/// `List<PhysicsForceRegion>` DataStream value.
pub fn encode_force_regions(list: &[JsonValue]) -> Result<Vec<u8>> {
    let mut w = DataWriter::new();
    w.write_vlq_u64(list.len() as u64);
    for o in list {
        let kind = o.get("type").and_then(JsonValue::as_str).context("force region requires 'type'")?.to_ascii_lowercase();
        match kind.as_str() {
            "directionalforceregion" => {
                w.write_u8(0);
                write_poly(&mut w, &region(o)?);
                write_opt(&mut w, opt_f32(o, "xTargetVelocity")?);
                write_opt(&mut w, opt_f32(o, "yTargetVelocity")?);
                w.write_f32(req_f32(o, "controlForce")?);
                write_filter(&mut w, o)?;
            }
            "radialforceregion" => {
                w.write_u8(1);
                let center = match o.get("center") { Some(c) => v2_from_json(c, "center")?, None => [0.0, 0.0] };
                w.write_f32(center[0]);
                w.write_f32(center[1]);
                w.write_f32(req_f32(o, "outerRadius")?);
                w.write_f32(req_f32(o, "innerRadius")?);
                w.write_f32(req_f32(o, "targetRadialVelocity")?);
                w.write_f32(req_f32(o, "controlForce")?);
                write_filter(&mut w, o)?;
            }
            "gradientforceregion" => {
                w.write_u8(2);
                write_poly(&mut w, &region(o)?);
                let g = o.get("gradient").and_then(JsonValue::as_array).context("gradient line")?;
                let a = v2_from_json(g.first().context("gradient start")?, "gradient")?;
                let b = v2_from_json(g.get(1).context("gradient end")?, "gradient")?;
                for v in [a[0], a[1], b[0], b[1]] { w.write_f32(v); }
                w.write_f32(req_f32(o, "baseTargetVelocity")?);
                w.write_f32(req_f32(o, "baseControlForce")?);
                write_filter(&mut w, o)?;
            }
            other => bail!("No such physics force region type '{other}'"),
        }
    }
    Ok(w.into_inner())
}

/// `PhysicsCategoryFilter`.
#[derive(Debug, Clone, PartialEq)]
pub struct CategoryFilter { pub whitelist: bool, pub categories: Vec<String> }
impl CategoryFilter {
    /// `PhysicsCategoryFilter::check`.
    pub fn check(&self, other: &[String]) -> bool {
        let intersection = self.categories.iter().any(|c| other.contains(c));
        if self.whitelist { intersection } else { !intersection }
    }
}

/// `PhysicsForceRegion` (Directional / Radial / Gradient).
#[derive(Debug, Clone, PartialEq)]
pub enum ForceRegion {
    Directional { region: PolyF, x_target: Option<f32>, y_target: Option<f32>, control_force: f32, filter: CategoryFilter },
    Radial { center: [f32; 2], outer_radius: f32, inner_radius: f32, target_radial_velocity: f32, control_force: f32, filter: CategoryFilter },
    Gradient { region: PolyF, gradient: super::poly::LineF, base_target_velocity: f32, base_control_force: f32, filter: CategoryFilter },
}

pub(crate) fn read_filter(o: &JsonValue) -> Result<CategoryFilter> {
    let whitelist = o.get("categoryWhitelist");
    let blacklist = o.get("categoryBlacklist");
    if whitelist.is_some() && blacklist.is_some() { bail!("Cannot specify both a physics category whitelist and blacklist"); }
    let list = whitelist.or(blacklist);
    let mut categories: Vec<String> = list.and_then(JsonValue::as_array)
        .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    categories.sort();
    categories.dedup();
    Ok(CategoryFilter { whitelist: whitelist.is_some(), categories })
}

impl ForceRegion {
    /// `jsonToPhysicsForceRegion`.
    pub fn from_json(o: &JsonValue) -> Result<Self> {
        let kind = o.get("type").and_then(JsonValue::as_str).context("force region requires 'type'")?.to_ascii_lowercase();
        Ok(match kind.as_str() {
            "directionalforceregion" => Self::Directional {
                region: region(o)?, x_target: opt_f32(o, "xTargetVelocity")?, y_target: opt_f32(o, "yTargetVelocity")?,
                control_force: req_f32(o, "controlForce")?, filter: read_filter(o)?,
            },
            "radialforceregion" => Self::Radial {
                center: match o.get("center") { Some(c) => v2_from_json(c, "center")?, None => [0.0, 0.0] },
                outer_radius: req_f32(o, "outerRadius")?, inner_radius: req_f32(o, "innerRadius")?,
                target_radial_velocity: req_f32(o, "targetRadialVelocity")?, control_force: req_f32(o, "controlForce")?,
                filter: read_filter(o)?,
            },
            "gradientforceregion" => {
                let g = o.get("gradient").and_then(JsonValue::as_array).context("gradient line")?;
                let min = v2_from_json(g.first().context("gradient start")?, "gradient")?;
                let max = v2_from_json(g.get(1).context("gradient end")?, "gradient")?;
                Self::Gradient {
                    region: region(o)?, gradient: super::poly::LineF { min, max },
                    base_target_velocity: req_f32(o, "baseTargetVelocity")?, base_control_force: req_f32(o, "baseControlForce")?,
                    filter: read_filter(o)?,
                }
            }
            other => bail!("No such physics force region type '{other}'"),
        })
    }
    pub fn filter(&self) -> &CategoryFilter {
        match self { Self::Directional { filter, .. } | Self::Radial { filter, .. } | Self::Gradient { filter, .. } => filter }
    }
    /// `*ForceRegion::boundBox` (Radial: RectF::withCenter(center, outerRadius)
    /// as in Vanilla, i.e. a box of side outerRadius).
    pub fn bound_box(&self) -> RectF {
        match self {
            Self::Directional { region, .. } | Self::Gradient { region, .. } => region.bound_box(),
            Self::Radial { center, outer_radius, .. } => {
                let h = outer_radius / 2.0;
                RectF::new(center[0] - h, center[1] - h, center[0] + h, center[1] + h)
            }
        }
    }
    /// `*ForceRegion::translate`.
    pub fn translate(&mut self, d: [f32; 2]) {
        match self {
            Self::Directional { region, .. } => region.translate(d),
            Self::Radial { center, .. } => { center[0] += d[0]; center[1] += d[1]; }
            Self::Gradient { region, gradient, .. } => {
                region.translate(d);
                gradient.min = super::poly::add(gradient.min, d);
                gradient.max = super::poly::add(gradient.max, d);
            }
        }
    }
}

/// One force region with the PhysicsEntity that owns it.
#[derive(Debug, Clone)]
pub struct ForceRegionEntry { pub owner: i32, pub region: ForceRegion, pub bound_box: RectF }

thread_local! {
    /// Force regions of the World currently ticking on this owner thread
    /// (WorldServer `query<PhysicsEntity>` + `forceRegions()`), published once
    /// per tick. One World ticks at a time per thread.
    static WORLD_FORCE_REGIONS: std::cell::RefCell<std::sync::Arc<[ForceRegionEntry]>> =
        std::cell::RefCell::new(std::sync::Arc::from(Vec::new()));
}
pub fn set_world_force_regions(regions: Vec<ForceRegionEntry>) {
    WORLD_FORCE_REGIONS.with(|r| *r.borrow_mut() = std::sync::Arc::from(regions));
}
pub fn world_force_regions() -> std::sync::Arc<[ForceRegionEntry]> {
    WORLD_FORCE_REGIONS.with(|r| r.borrow().clone())
}

/// `PolyF::clip` (Sutherland-Hodgman against a convex clip polygon).
pub fn clip(input: &PolyF, convex_clip: &PolyF) -> PolyF {
    use super::poly::{sub, add, mul};
    if input.vertexes.is_empty() { return input.clone(); }
    let cross = |a: [f32; 2], b: [f32; 2]| a[0] * b[1] - a[1] * b[0];
    let inside = |e0: [f32; 2], e1: [f32; 2], p: [f32; 2]| cross(sub(e1, e0), sub(p, e0)) > 0.0;
    // Infinite-line intersection of the clip edge with segment s-e.
    let intersect = |e0: [f32; 2], e1: [f32; 2], s: [f32; 2], e: [f32; 2]| {
        let a = sub(e1, e0);
        let b = sub(e, s);
        let denom = cross(a, b);
        if denom == 0.0 { return s; }
        let t = cross(sub(s, e0), b) / denom;
        add(e0, mul(a, t))
    };
    let mut output = input.vertexes.clone();
    let n = convex_clip.vertexes.len();
    for i in 0..n {
        if output.is_empty() { break; }
        let e0 = convex_clip.vertexes[i];
        let e1 = convex_clip.vertexes[(i + 1) % n];
        let input_vertexes = std::mem::take(&mut output);
        let mut s = *input_vertexes.last().unwrap();
        for &e in &input_vertexes {
            if inside(e0, e1, e) {
                if !inside(e0, e1, s) { output.push(intersect(e0, e1, s, e)); }
                output.push(e);
            } else if inside(e0, e1, s) {
                output.push(intersect(e0, e1, s, e));
            }
            s = e;
        }
    }
    PolyF::new(output)
}
