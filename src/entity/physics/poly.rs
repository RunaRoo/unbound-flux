//! 2D geometry used by the physics port: `Vec2F`, `RectF`, `RectI`, `LineF`
//! and `PolyF` with exactly the arithmetic of `Vector`,
//! `Rect`, `Line` and `Poly`.
//! Every function cites the Vanilla template it reproduces; float operation
//! order is kept so results match the original bit for bit where possible.

use anyhow::{Context, Result, bail};
use serde_json::Value as JsonValue;

pub type V2 = [f32; 2];

#[inline] pub fn v2(x: f32, y: f32) -> V2 { [x, y] }
#[inline] pub fn add(a: V2, b: V2) -> V2 { [a[0] + b[0], a[1] + b[1]] }
#[inline] pub fn sub(a: V2, b: V2) -> V2 { [a[0] - b[0], a[1] - b[1]] }
#[inline] pub fn mul(a: V2, s: f32) -> V2 { [a[0] * s, a[1] * s] }
#[inline] pub fn div(a: V2, s: f32) -> V2 { [a[0] / s, a[1] / s] }
#[inline] pub fn neg(a: V2) -> V2 { [-a[0], -a[1]] }
/// Vanilla `Vector::operator*(Vector)` (dot product).
#[inline] pub fn dot(a: V2, b: V2) -> f32 { a[0] * b[0] + a[1] * b[1] }
#[inline] pub fn mag_sq(a: V2) -> f32 { a[0] * a[0] + a[1] * a[1] }
#[inline] pub fn mag(a: V2) -> f32 { mag_sq(a).sqrt() }
/// Vanilla `Vector::rot90`: (-y, x).
#[inline] pub fn rot90(a: V2) -> V2 { [-a[1], a[0]] }
/// Vanilla `Vector::normalized` / `vnorm`: a zero vector stays zero.
#[inline]
pub fn normalized(a: V2) -> V2 {
    let m = mag(a);
    if m != 0.0 { div(a, m) } else { a }
}
/// Vanilla `Vector::angle`: atan2(y, x).
#[inline] pub fn angle(a: V2) -> f32 { a[1].atan2(a[0]) }
/// Vanilla `Vector::withAngle`.
#[inline] pub fn with_angle(angle: f32, magnitude: f32) -> V2 { [angle.cos() * magnitude, angle.sin() * magnitude] }
/// Vanilla `Vector::rotate`.
#[inline]
pub fn rotate(a: V2, angle: f32) -> V2 {
    let (sina, cosa) = (angle.sin(), angle.cos());
    [a[0] * cosa - a[1] * sina, a[0] * sina + a[1] * cosa]
}
/// Vanilla `Vector::angleBetweenNormalized`: acos of the dot product
/// (unclamped, like the original).
#[inline] pub fn angle_between_normalized(a: V2, b: V2) -> f32 { dot(a, b).acos() }

pub fn v2_from_json(value: &JsonValue, what: &str) -> Result<V2> {
    let array = value.as_array().with_context(|| format!("{what} must be a 2D vector"))?;
    if array.len() != 2 { bail!("{what} must have two components"); }
    let x = array[0].as_f64().with_context(|| format!("{what}[0] must be a number"))? as f32;
    let y = array[1].as_f64().with_context(|| format!("{what}[1] must be a number"))? as f32;
    if !x.is_finite() || !y.is_finite() { bail!("{what} must be finite"); }
    Ok([x, y])
}

/// Vanilla `Box<float, 2>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub min: V2,
    pub max: V2,
}

impl RectF {
    pub const fn new(x_min: f32, y_min: f32, x_max: f32, y_max: f32) -> Self {
        Self { min: [x_min, y_min], max: [x_max, y_max] }
    }
    /// `Box::null`: min = max(), max = lowest(); combining anything into it
    /// yields that thing.
    pub const fn null() -> Self { Self { min: [f32::MAX, f32::MAX], max: [f32::MIN, f32::MIN] } }
    pub fn with_size(min: V2, size: V2) -> Self { Self { min, max: add(min, size) } }
    pub fn from_array(b: [f32; 4]) -> Self { Self::new(b[0], b[1], b[2], b[3]) }
    pub fn to_array(self) -> [f32; 4] { [self.min[0], self.min[1], self.max[0], self.max[1]] }
    pub fn x_min(&self) -> f32 { self.min[0] }
    pub fn y_min(&self) -> f32 { self.min[1] }
    pub fn x_max(&self) -> f32 { self.max[0] }
    pub fn y_max(&self) -> f32 { self.max[1] }
    pub fn width(&self) -> f32 { self.max[0] - self.min[0] }
    pub fn height(&self) -> f32 { self.max[1] - self.min[1] }
    pub fn volume(&self) -> f32 { self.width() * self.height() }
    pub fn center(&self) -> V2 { div(add(self.min, self.max), 2.0) }
    pub fn is_null(&self) -> bool { *self == Self::null() }
    /// `Box::isEmpty`: any extent <= 0.
    pub fn is_empty(&self) -> bool { self.max[0] <= self.min[0] || self.max[1] <= self.min[1] }
    pub fn combine(&mut self, b: &RectF) {
        self.min = [b.min[0].min(self.min[0]), b.min[1].min(self.min[1])];
        self.max = [b.max[0].max(self.max[0]), b.max[1].max(self.max[1])];
    }
    pub fn combine_point(&mut self, p: V2) {
        self.min = [self.min[0].min(p[0]), self.min[1].min(p[1])];
        self.max = [self.max[0].max(p[0]), self.max[1].max(p[1])];
    }
    pub fn bound_box_of(a: V2, b: V2) -> Self {
        let mut r = Self::null();
        r.combine_point(a);
        r.combine_point(b);
        r
    }
    pub fn pad(&mut self, amount: f32) {
        self.min = [self.min[0] - amount, self.min[1] - amount];
        self.max = [self.max[0] + amount, self.max[1] + amount];
    }
    pub fn padded(mut self, amount: f32) -> Self { self.pad(amount); self }
    pub fn translate(&mut self, d: V2) { self.min = add(self.min, d); self.max = add(self.max, d); }
    pub fn translated(mut self, d: V2) -> Self { self.translate(d); self }
    /// `Box::intersects(b, includeEdges)`.
    pub fn intersects(&self, b: &RectF, include_edges: bool) -> bool {
        for i in 0..2 {
            if include_edges {
                if self.max[i] < b.min[i] || b.max[i] < self.min[i] { return false; }
            } else if self.max[i] <= b.min[i] || b.max[i] <= self.min[i] {
                return false;
            }
        }
        true
    }
    /// `Box::overlap` (may be negative when the boxes are disjoint).
    pub fn overlap(&self, b: &RectF) -> RectF {
        RectF {
            min: [self.min[0].max(b.min[0]), self.min[1].max(b.min[1])],
            max: [self.max[0].min(b.max[0]), self.max[1].min(b.max[1])],
        }
    }
}

impl Default for RectF {
    fn default() -> Self { RectF::null() }
}

/// Vanilla `Box<int, 2>` (max exclusive in tile iteration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RectI {
    pub min: [i32; 2],
    pub max: [i32; 2],
}

impl RectI {
    pub const fn new(x_min: i32, y_min: i32, x_max: i32, y_max: i32) -> Self {
        Self { min: [x_min, y_min], max: [x_max, y_max] }
    }
    /// `RectI::integral`: floor(min), ceil(max).
    pub fn integral(r: &RectF) -> Self {
        Self::new(r.min[0].floor() as i32, r.min[1].floor() as i32, r.max[0].ceil() as i32, r.max[1].ceil() as i32)
    }
    pub fn padded(self, amount: i32) -> Self {
        Self::new(self.min[0] - amount, self.min[1] - amount, self.max[0] + amount, self.max[1] + amount)
    }
    pub fn is_empty(&self) -> bool { self.max[0] <= self.min[0] || self.max[1] <= self.min[1] }
    pub fn width(&self) -> i32 { self.max[0] - self.min[0] }
    pub fn height(&self) -> i32 { self.max[1] - self.min[1] }
}

/// Vanilla `Line<float, 2>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineF {
    pub min: V2,
    pub max: V2,
}

impl LineF {
    pub fn diff(&self) -> V2 { sub(self.max, self.min) }
    pub fn eval(&self, t: f32) -> V2 { add(self.min, mul(self.diff(), t)) }
    /// `Line::intersects(line)` (finite segments, Vanilla coincidence rule;
    /// vectors compare lexicographically like `std::array`).
    pub fn intersects(&self, other: &LineF) -> bool {
        let near_zero = |x: f32| x.abs() <= f32::MIN_POSITIVE * 2.0;
        let cross = |u: V2, v: V2| u[0] * v[1] - u[1] * v[0];
        let lex = |u: V2, v: V2| u[0].partial_cmp(&v[0]).map(|o| o.then(u[1].partial_cmp(&v[1]).unwrap_or(std::cmp::Ordering::Equal)));
        let (a, b, c, d) = (self.min, self.max, other.min, other.max);
        let ab = self.diff();
        let cd = other.diff();
        let denom = cross(ab, cd);
        let x_numer = cross(a, b) * cd[0] - cross(c, d) * ab[0];
        let y_numer = cross(a, b) * cd[1] - cross(c, d) * ab[1];
        if near_zero(denom) {
            if near_zero(x_numer) && near_zero(y_numer) {
                use std::cmp::Ordering::*;
                let ge = |u, v| matches!(lex(u, v), Some(Greater | Equal));
                let le = |u, v| matches!(lex(u, v), Some(Less | Equal));
                (ge(a, c) && le(a, d)) || (ge(c, a) && le(c, b))
            } else {
                false
            }
        } else {
            let ta = cross(sub(c, a), cd) / denom;
            let tb = cross(sub(c, a), ab) / denom;
            (0.0..=1.0).contains(&ta) && (0.0..=1.0).contains(&tb)
        }
    }

    /// `Line::lineProjection`.
    pub fn line_projection(&self, p: V2) -> f32 {
        let d = self.diff();
        ((p[0] - self.min[0]) * d[0] + (p[1] - self.min[1]) * d[1]) / mag_sq(d)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct IntersectResult {
    pub intersects: bool,
    pub overlap: V2,
}

/// Vanilla `Polygon<float>`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PolyF {
    pub vertexes: Vec<V2>,
}

impl PolyF {
    pub fn new(vertexes: Vec<V2>) -> Self { Self { vertexes } }

    /// `jsonToPolyF`: an array of 2D vectors, then `fixInsideOutPoly`
    /// (clockwise polygons are reversed, so separation normals point out).
    pub fn from_json(value: &JsonValue, what: &str) -> Result<Self> {
        let array = value.as_array().with_context(|| format!("{what} must be an array of vertices"))?;
        let mut vertexes: Vec<V2> = array.iter().enumerate()
            .map(|(i, vertex)| v2_from_json(vertex, &format!("{what}[{i}]")))
            .collect::<Result<_>>()?;
        if vertexes.len() > 2 {
            let side0 = [vertexes[1][0] - vertexes[0][0], vertexes[1][1] - vertexes[0][1]];
            let side1 = [vertexes[2][0] - vertexes[1][0], vertexes[2][1] - vertexes[1][1]];
            if side1[0] * side0[1] - side1[1] * side0[0] > 0.0 { vertexes.reverse(); }
        }
        Ok(Self { vertexes })
    }

    pub fn to_json(&self) -> JsonValue {
        JsonValue::Array(self.vertexes.iter().map(|v| serde_json::json!([v[0], v[1]])).collect())
    }

    /// `PolyF(RectF)`: counter-clockwise from the bottom left.
    pub fn from_rect(r: &RectF) -> Self {
        Self { vertexes: vec![r.min, [r.max[0], r.min[1]], r.max, [r.min[0], r.max[1]]] }
    }

    pub fn is_null(&self) -> bool { self.vertexes.is_empty() }
    pub fn sides(&self) -> usize { self.vertexes.len() }
    pub fn vertex(&self, i: usize) -> V2 { self.vertexes[i % self.vertexes.len()] }

    /// `Polygon::side` / `sideAt`.
    pub fn side(&self, i: usize) -> LineF {
        let i = i % self.vertexes.len();
        if i == self.vertexes.len() - 1 {
            LineF { min: self.vertexes[i], max: self.vertexes[0] }
        } else {
            LineF { min: self.vertexes[i], max: self.vertexes[i + 1] }
        }
    }

    /// `Polygon::normal`.
    pub fn normal(&self, i: usize) -> V2 {
        let d = self.side(i).diff();
        if d == [0.0, 0.0] { return [0.0, 0.0]; }
        normalized(rot90(d))
    }

    pub fn translate(&mut self, d: V2) {
        for v in &mut self.vertexes { *v = add(*v, d); }
    }

    pub fn translated(&self, d: V2) -> Self {
        let mut p = self.clone();
        p.translate(d);
        p
    }

    /// `Polygon::rotate(a, Vertex())`.
    pub fn rotate(&mut self, a: f32) {
        for v in &mut self.vertexes { *v = rotate(*v, a); }
    }

    /// `Polygon::center`: vertex average (NaN for a null poly, like Vanilla's
    /// 0/0; callers never ask a null poly for its center).
    pub fn center(&self) -> V2 {
        let mut sum = [0.0f32, 0.0f32];
        for v in &self.vertexes { sum = add(sum, *v); }
        div(sum, self.vertexes.len() as f32)
    }

    /// `Polygon::boundBox` (null rect for a null poly).
    pub fn bound_box(&self) -> RectF {
        let mut r = RectF::null();
        for v in &self.vertexes { r.combine_point(*v); }
        r
    }

    /// `Polygon::convexArea`.
    pub fn convex_area(&self) -> f32 {
        let mut area = 0.0f32;
        let n = self.vertexes.len();
        for i in 0..n {
            let v1 = self.vertexes[i];
            let v2 = if i == n - 1 { self.vertexes[0] } else { self.vertexes[i + 1] };
            area += 0.5 * (v1[0] * v2[1] - v1[1] * v2[0]);
        }
        area
    }

    /// `Polygon::satIntersection`. Both edge loops project `self` low and
    /// `p` high, exactly like the original accumSeparator.
    pub fn sat_intersection(&self, p: &PolyF) -> IntersectResult {
        let accum = |axis: V2, shortest: &mut f32, sep: &mut V2| {
            let mut my_low = f32::MAX;
            let mut target_high = f32::MIN;
            for v in &self.vertexes {
                let pr = axis[0] * v[0] + axis[1] * v[1];
                if pr < my_low { my_low = pr; }
            }
            for v in &p.vertexes {
                let pr = axis[0] * v[0] + axis[1] * v[1];
                if pr > target_high { target_high = pr; }
            }
            let overlap = target_high - my_low;
            if overlap < *shortest {
                *shortest = overlap;
                *sep = axis;
            }
        };
        let mut overlap = f32::MAX;
        let mut separating = [0.0f32, 0.0f32];
        if let Some(&last) = self.vertexes.last() {
            let mut pv = last;
            for &v in &self.vertexes {
                let side_normal = sub(pv, v);
                if side_normal != [0.0, 0.0] {
                    accum(neg(normalized(rot90(side_normal))), &mut overlap, &mut separating);
                }
                pv = v;
            }
        }
        if let Some(&last) = p.vertexes.last() {
            let mut pv = last;
            for &v in &p.vertexes {
                let side_normal = sub(pv, v);
                if side_normal != [0.0, 0.0] {
                    accum(normalized(rot90(side_normal)), &mut overlap, &mut separating);
                }
                pv = v;
            }
        }
        IntersectResult { intersects: overlap > 0.0, overlap: mul(separating, overlap) }
    }

    /// `Polygon::directionalSatIntersection`.
    pub fn directional_sat_intersection(&self, p: &PolyF, direction: V2, choose_sign: bool) -> IntersectResult {
        let accum = |axis: V2, shortest: &mut f32, final_sep: &mut V2| {
            let mut my_low = f32::MAX;
            let mut target_high = f32::MIN;
            for v in &self.vertexes {
                let pr = axis[0] * v[0] + axis[1] * v[1];
                if pr < my_low { my_low = pr; }
            }
            for v in &p.vertexes {
                let pr = axis[0] * v[0] + axis[1] * v[1];
                if pr > target_high { target_high = pr; }
            }
            let overlap = target_high - my_low;
            if overlap <= 0.0 {
                if overlap < *shortest {
                    *shortest = overlap;
                    *final_sep = axis;
                }
                return;
            }
            let axis_dot = dot(direction, axis);
            if axis_dot == 0.0 { return; }
            let proj_overlap = overlap / axis_dot;
            if choose_sign {
                let abs_proj = if proj_overlap >= 0.0 { proj_overlap } else { -proj_overlap };
                if abs_proj < *shortest {
                    *shortest = abs_proj;
                    *final_sep = mul(direction, proj_overlap / abs_proj);
                }
            } else if proj_overlap >= 0.0 && proj_overlap < *shortest {
                *shortest = proj_overlap;
                *final_sep = direction;
            }
        };
        let mut overlap = f32::MAX;
        let mut separating = [0.0f32, 0.0f32];
        if let Some(&last) = self.vertexes.last() {
            let mut pv = last;
            for &v in &self.vertexes {
                let side_normal = sub(pv, v);
                if side_normal != [0.0, 0.0] {
                    accum(neg(normalized(rot90(side_normal))), &mut overlap, &mut separating);
                }
                pv = v;
            }
        }
        if let Some(&last) = p.vertexes.last() {
            let mut pv = last;
            for &v in &p.vertexes {
                let side_normal = sub(pv, v);
                if side_normal != [0.0, 0.0] {
                    accum(normalized(rot90(side_normal)), &mut overlap, &mut separating);
                }
                pv = v;
            }
        }
        IntersectResult { intersects: overlap > 0.0, overlap: mul(separating, overlap) }
    }

    /// `Polygon::windingNumber`.
    pub fn winding_number(&self, p: V2) -> i32 {
        let is_left = |p0: V2, p1: V2, p2: V2| (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p2[0] - p0[0]) * (p1[1] - p0[1]);
        let mut wn = 0;
        let n = self.vertexes.len();
        for i in 0..n {
            let first = self.vertexes[i];
            let second = if i == n - 1 { self.vertexes[0] } else { self.vertexes[i + 1] };
            if first[1] <= p[1] {
                if second[1] > p[1] && is_left(first, second, p) > 0.0 { wn += 1; }
            } else if second[1] <= p[1] && is_left(first, second, p) < 0.0 {
                wn -= 1;
            }
        }
        wn
    }
    /// `Polygon::contains`.
    pub fn contains(&self, p: V2) -> bool { self.winding_number(p) != 0 }

    /// `Polygon::lineIntersection(line).isValid()`: the start point is inside
    /// or the segment crosses a side.
    pub fn line_intersects(&self, line: &LineF) -> bool {
        if self.contains(line.min) { return true; }
        (0..self.vertexes.len()).any(|i| line.intersects(&self.side(i)))
    }

    /// `Polygon::intersects(Polygon)`.
    pub fn intersects(&self, p: &PolyF) -> bool { self.sat_intersection(p).intersects }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sat_separates_overlapping_boxes_along_the_shortest_axis() {
        let a = PolyF::from_rect(&RectF::new(0.0, 0.0, 1.0, 1.0));
        let b = PolyF::from_rect(&RectF::new(0.0, -0.9, 1.0, 0.1));
        let r = a.sat_intersection(&b);
        assert!(r.intersects);
        assert!((r.overlap[1] - 0.1).abs() < 1e-5 && r.overlap[0].abs() < 1e-5);
    }
}

#[cfg(test)]
mod inside_out_tests {
    use super::PolyF;
    #[test]
    fn clockwise_json_polygons_are_reversed_like_fix_inside_out_poly() {
        // rustick collisionPoly (clockwise): Vanilla stores it reversed.
        let poly = PolyF::from_json(&serde_json::json!([[0.75, 1.5], [1.5, 0.75], [1.5, -0.75], [0.75, -1.5],
            [-0.75, -1.5], [-1.5, -0.75], [-1.5, 0.75], [-0.75, 1.5]]), "p").unwrap();
        assert_eq!(poly.vertexes[0], [-0.75, 1.5]);
        assert_eq!(poly.vertexes[1], [-1.5, 0.75]);
        // Counter-clockwise input is kept.
        let ccw = PolyF::from_json(&serde_json::json!([[0, 0], [1, 0], [1, 1]]), "p").unwrap();
        assert_eq!(ccw.vertexes, vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]]);
    }
}
