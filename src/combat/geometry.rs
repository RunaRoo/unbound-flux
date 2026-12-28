//! Polygon / line geometry used by combat, ported from Vanilla
//! `Poly`, `Line` and `WorldGeometry`.
//! Only the operations the DamageManager needs are ported; each cites its
//! original. Floating point order of operations follows the original.
use crate::game::{Vec2, WorldGeometry};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

pub type V = Vec2<f32>;

#[inline] pub fn v(x: f32, y: f32) -> V { Vec2::new(x, y) }
#[inline] pub fn add(a: V, b: V) -> V { v(a.x + b.x, a.y + b.y) }
#[inline] pub fn sub(a: V, b: V) -> V { v(a.x - b.x, a.y - b.y) }
#[inline] pub fn mul(a: V, s: f32) -> V { v(a.x * s, a.y * s) }
/// Vanilla `Vector::operator^` (2D cross product).
#[inline] pub fn cross(a: V, b: V) -> f32 { a.x * b.y - a.y * b.x }
#[inline] pub fn magnitude(a: V) -> f32 { (a.x * a.x + a.y * a.y).sqrt() }
/// Vanilla `Vector::normalized`: zero vector stays zero.
pub fn normalized(a: V) -> V {
    let m = magnitude(a);
    if m == 0.0 { v(0.0, 0.0) } else { v(a.x / m, a.y / m) }
}
/// Vanilla `Vector::rot90`.
#[inline] pub fn rot90(a: V) -> V { v(-a.y, a.x) }
/// Vanilla `Array::operator<` (lexicographic).
#[inline] fn lt(a: V, b: V) -> bool { a.x < b.x || (a.x == b.x && a.y < b.y) }
#[inline] fn le(a: V, b: V) -> bool { !lt(b, a) }
#[inline] fn ge(a: V, b: V) -> bool { !lt(a, b) }
/// Vanilla `nearZero<float>`: |x| <= FLT_MIN * 2.
#[inline] fn near_zero(x: f32) -> bool { x.abs() <= f32::MIN_POSITIVE * 2.0 }
#[inline] fn near_equal(a: f32, b: f32) -> bool { near_zero(a - b) }

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line2 { pub min: V, pub max: V }

pub struct LineIntersection { pub intersects: bool, pub t: f32, pub point: V }

impl Line2 {
    pub fn new(min: V, max: V) -> Self { Self { min, max } }
    pub fn diff(&self) -> V { sub(self.max, self.min) }
    pub fn length(&self) -> f32 { magnitude(self.diff()) }
    pub fn translate(&mut self, t: V) { self.min = add(self.min, t); self.max = add(self.max, t); }
    pub fn translated(&self, t: V) -> Self { Self::new(add(self.min, t), add(self.max, t)) }
    pub fn reverse(&mut self) { std::mem::swap(&mut self.min, &mut self.max); }
    /// Vanilla `Line::makePositive`.
    pub fn make_positive(&mut self) -> bool {
        if self.min.x < self.max.x { return false; }
        if self.min.x > self.max.x { self.reverse(); return true; }
        if self.min.y > self.max.y { self.reverse(); return true; }
        false
    }

    /// Vanilla `Line<float,2>::intersection`.
    pub fn intersection(&self, l2: &Line2, infinite: bool) -> LineIntersection {
        let (a, b, c, d) = (self.min, self.max, l2.min, l2.max);
        let ab = self.diff();
        let cd = l2.diff();
        let denom = cross(ab, cd);
        let x_numer = cross(a, b) * cd.x - cross(c, d) * ab.x;
        let y_numer = cross(a, b) * cd.y - cross(c, d) * ab.y;
        if near_zero(denom) {
            if near_zero(x_numer) && near_zero(y_numer) {
                let intersects = infinite || (ge(a, c) && le(a, d)) || (ge(c, a) && le(c, b));
                let point = if intersects {
                    if infinite { v(-f32::MAX, -f32::MAX) } else if lt(a, c) { c } else { a }
                } else { v(0.0, 0.0) };
                let t = if lt(a, c) {
                    if c.x != a.x { (c.x - a.x) / ab.x } else { (c.y - a.y) / ab.y }
                } else if lt(d, a) {
                    if d.x != a.x { (d.x - a.x) / ab.x } else { (d.y - a.y) / ab.y }
                } else { 0.0 };
                LineIntersection { intersects, t, point }
            } else {
                LineIntersection { intersects: false, t: f32::MAX, point: v(0.0, 0.0) }
            }
        } else {
            let ta = cross(sub(c, a), cd) / denom;
            let tb = cross(sub(c, a), ab) / denom;
            let intersects = infinite || (ta >= 0.0 && ta <= 1.0 && tb >= 0.0 && tb <= 1.0);
            let _glances = !infinite && intersects
                && (near_zero(ta) || near_equal(ta, 1.0) || near_zero(tb) || near_equal(tb, 1.0));
            LineIntersection { intersects, t: ta, point: v(ta * (b.x - a.x) + a.x, ta * (b.y - a.y) + a.y) }
        }
    }
    pub fn intersects(&self, l2: &Line2) -> bool { self.intersection(l2, false).intersects }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Poly { pub vertexes: Vec<V> }

impl Poly {
    pub fn new(vertexes: Vec<V>) -> Self { Self { vertexes } }
    pub fn is_null(&self) -> bool { self.vertexes.is_empty() }
    pub fn sides(&self) -> usize { self.vertexes.len() }
    /// Vanilla `Polygon::sideAt` / `side`.
    pub fn side(&self, i: usize) -> Line2 {
        let i = i % self.vertexes.len();
        let next = if i == self.vertexes.len() - 1 { 0 } else { i + 1 };
        Line2::new(self.vertexes[i], self.vertexes[next])
    }
    pub fn translate(&mut self, t: V) { for p in &mut self.vertexes { *p = add(*p, t); } }
    pub fn translated(&self, t: V) -> Self { let mut p = self.clone(); p.translate(t); p }
    /// Vanilla `Polygon::center` (vertex average).
    pub fn center(&self) -> V {
        let mut sum = v(0.0, 0.0);
        for p in &self.vertexes { sum = add(sum, *p); }
        let n = self.vertexes.len() as f32;
        v(sum.x / n, sum.y / n)
    }
    /// Vanilla `Polygon::boundBox` as [xMin, yMin, xMax, yMax]; null poly gives None.
    pub fn bound_box(&self) -> Option<[f32; 4]> {
        let first = *self.vertexes.first()?;
        let mut b = [first.x, first.y, first.x, first.y];
        for p in &self.vertexes[1..] {
            b[0] = b[0].min(p.x); b[1] = b[1].min(p.y); b[2] = b[2].max(p.x); b[3] = b[3].max(p.y);
        }
        Some(b)
    }
    /// Vanilla `Polygon::rotate` around the origin.
    pub fn rotate(&mut self, angle: f32) {
        if angle == 0.0 { return; }
        let (s, c) = angle.sin_cos();
        for p in &mut self.vertexes { *p = v(p.x * c - p.y * s, p.x * s + p.y * c); }
    }
    /// Vanilla `Polygon::windingNumber`.
    fn winding_number(&self, p: V) -> i32 {
        let is_left = |p0: V, p1: V, p2: V| (p1.x - p0.x) * (p2.y - p0.y) - (p2.x - p0.x) * (p1.y - p0.y);
        let mut wn = 0;
        let n = self.vertexes.len();
        for i in 0..n {
            let first = self.vertexes[i];
            let second = if i == n - 1 { self.vertexes[0] } else { self.vertexes[i + 1] };
            if first.y <= p.y {
                if second.y > p.y && is_left(first, second, p) > 0.0 { wn += 1; }
            } else if second.y <= p.y && is_left(first, second, p) < 0.0 {
                wn -= 1;
            }
        }
        wn
    }
    pub fn contains(&self, p: V) -> bool { self.winding_number(p) != 0 }

    /// Vanilla `Polygon::satIntersection(...).intersects`.
    pub fn intersects_poly(&self, p: &Poly) -> bool {
        let accum = |axis: V, shortest: &mut f32| {
            let mut my_low = f32::MAX;
            let mut target_high = f32::MIN;
            for q in &self.vertexes { let d = axis.x * q.x + axis.y * q.y; if d < my_low { my_low = d; } }
            for q in &p.vertexes { let d = axis.x * q.x + axis.y * q.y; if d > target_high { target_high = d; } }
            let overlap = target_high - my_low;
            if overlap < *shortest { *shortest = overlap; }
        };
        let mut overlap = f32::MAX;
        for (poly, sign) in [(self, -1.0f32), (p, 1.0f32)] {
            if let Some(&last) = poly.vertexes.last() {
                let mut pv = last;
                for &q in &poly.vertexes {
                    let side_normal = sub(pv, q);
                    if side_normal != v(0.0, 0.0) {
                        accum(mul(normalized(rot90(side_normal)), sign), &mut overlap);
                    }
                    pv = q;
                }
            }
        }
        overlap > 0.0
    }

    /// Vanilla `Polygon::intersects(Line)`.
    pub fn intersects_line(&self, l: &Line2) -> bool {
        if self.contains(l.min) || self.contains(l.max) { return true; }
        (0..self.vertexes.len()).any(|i| l.intersects(&self.side(i)))
    }

    /// Vanilla `Polygon::lineIntersection` (nearest intersection point).
    pub fn line_intersection(&self, l: &Line2) -> Option<V> {
        if self.contains(l.min) { return Some(l.min); }
        let mut nearest: Option<(V, f32)> = None;
        for i in 0..self.vertexes.len() {
            let isect = l.intersection(&self.side(i), false);
            if isect.intersects && nearest.is_none_or(|(_, t)| isect.t < t) {
                nearest = Some((isect.point, isect.t));
            }
        }
        nearest.map(|(p, _)| p)
    }
    /// Vanilla `Polygon::add` (exact duplicates of the last vertex are kept,
    /// as in the original which only appends).
    fn add(&mut self, p: V) { self.vertexes.push(p); }
}

/// Vanilla `WorldGeometry::splitLine(line, preserveDirection)`.
pub fn split_line(g: WorldGeometry, mut line: Line2, preserve_direction: bool) -> Vec<Line2> {
    if g.width() == 0 { return vec![line]; }
    let w = g.width() as f32;
    let swap_direction = line.make_positive() && preserve_direction;
    let min_wrap = v(g.xwrap_f32(line.min.x), line.min.y);
    let mut line_wrap = Line2::new(min_wrap, add(min_wrap, line.diff()));
    if line_wrap.max.x > w {
        let boundary = Line2::new(v(w, 0.0), v(w, g.height() as f32));
        let intersection = line_wrap.intersection(&boundary, true).point;
        if swap_direction {
            vec![Line2::new(sub(line_wrap.max, v(w, 0.0)), v(0.0, intersection.y)),
                Line2::new(v(w, intersection.y), line_wrap.min)]
        } else {
            vec![Line2::new(line_wrap.min, v(w, intersection.y)),
                Line2::new(v(0.0, intersection.y), sub(line_wrap.max, v(w, 0.0)))]
        }
    } else {
        if swap_direction { line_wrap.reverse(); }
        vec![line_wrap]
    }
}

/// Vanilla `WorldGeometry::splitPoly`.
pub fn split_poly(g: WorldGeometry, poly: &Poly) -> Vec<Poly> {
    if poly.is_null() || g.width() == 0 { return vec![poly.clone()]; }
    let w = g.width() as f32;
    let mut res = [Poly::default(), Poly::default()];
    let mut select = 0usize;
    let right = Line2::new(v(w, 0.0), v(w, 1.0));
    let left = Line2::new(v(0.0, 0.0), v(0.0, 1.0));
    for i in 0..poly.sides() {
        let segment = poly.side(i);
        if (segment.min.x < 0.0) ^ (segment.max.x < 0.0) {
            let intersect = segment.intersection(&left, true).point;
            if segment.min.x < 0.0 {
                res[select].add(add(segment.min, v(w, 0.0)));
                res[select].add(v(w, intersect.y));
                select ^= 1;
                res[select].add(v(0.0, intersect.y));
            } else {
                res[select].add(segment.min);
                res[select].add(v(0.0, intersect.y));
                select ^= 1;
                res[select].add(v(w, intersect.y));
            }
        } else if (segment.min.x > w) ^ (segment.max.x > w) {
            let intersect = segment.intersection(&right, true).point;
            if segment.min.x > w {
                res[select].add(sub(segment.min, v(w, 0.0)));
                res[select].add(v(0.0, intersect.y));
                select ^= 1;
                res[select].add(v(w, intersect.y));
            } else {
                res[select].add(segment.min);
                res[select].add(v(w, intersect.y));
                select ^= 1;
                res[select].add(v(0.0, intersect.y));
            }
        } else if segment.min.x < 0.0 {
            res[select].add(add(segment.min, v(w, 0.0)));
        } else if segment.min.x > w {
            res[select].add(sub(segment.min, v(w, 0.0)));
        } else {
            res[select].add(segment.min);
        }
    }
    let [a, b] = res;
    if b.is_null() { return vec![a]; }
    if a.is_null() { return vec![b]; }
    vec![a, b]
}

/// Vanilla `WorldGeometry::polyIntersectsPoly`.
pub fn poly_intersects_poly(g: WorldGeometry, a: &Poly, b: &Poly) -> bool {
    let bs = split_poly(g, b);
    split_poly(g, a).iter().any(|a| bs.iter().any(|b| b.intersects_poly(a)))
}

/// Vanilla `WorldGeometry::lineIntersectsPoly`.
pub fn line_intersects_poly(g: WorldGeometry, line: &Line2, poly: &Poly) -> bool {
    let ps = split_poly(g, poly);
    split_line(g, *line, false).iter().any(|l| ps.iter().any(|p| p.intersects_line(l)))
}

/// Vanilla `WorldGeometry::lineIntersectsPolyAt`.
pub fn line_intersects_poly_at(g: WorldGeometry, line: &Line2, poly: &Poly) -> Option<V> {
    let ps = split_poly(g, poly);
    for l in split_line(g, *line, true) {
        for p in &ps {
            if let Some(point) = p.line_intersection(&l) { return Some(point); }
        }
    }
    None
}

/// Vanilla `WorldGeometry::diff` for vectors.
pub fn diff(g: WorldGeometry, a: V, b: V) -> V { v(g.diff_f32(a.x, b.x), a.y - b.y) }

/// Vanilla `WorldGeometry::rectOverlap`; rects are [xMin, yMin, xMax, yMax].
/// Returns None for an empty overlap (Vanilla `RectF::isEmpty`).
pub fn rect_overlap(g: WorldGeometry, r1: [f32; 4], r2: [f32; 4]) -> Option<[f32; 4]> {
    let nx = g.nearest_to_f32(r1[0], r2[0]);
    let ny = r2[1];
    let r2 = [nx, ny, nx + (r2[2] - r2[0]), ny + (r2[3] - r2[1])];
    let o = [r1[0].max(r2[0]), r1[1].max(r2[1]), r1[2].min(r2[2]), r1[3].min(r2[3])];
    (o[0] < o[2] && o[1] < o[3]).then_some(o)
}

/// Broad-phase area of a damage source, used like Vanilla
/// `World::forEachEntity(boundBox)` / `forEachEntityLine` before the exact
/// `queryHit` test. It may only over-include, never exclude a real hit.
pub enum DamageAreaBox { Rect(Option<[f32; 4]>), Line(Line2) }

impl DamageAreaBox {
    /// The world rectangle this area covers, None when it covers nothing.
    pub fn bounds(&self) -> Option<[f32; 4]> {
        match self {
            Self::Rect(rect) => *rect,
            Self::Line(line) => Some([line.min.x.min(line.max.x), line.min.y.min(line.max.y),
                line.min.x.max(line.max.x), line.min.y.max(line.max.y)]),
        }
    }

    pub fn touches(&self, g: WorldGeometry, rect: [f32; 4]) -> bool {
        match self {
            Self::Rect(None) => false,
            Self::Rect(Some(a)) => {
                let x = g.nearest_to_f32(a[0], rect[0]);
                let b = [x, rect[1], x + (rect[2] - rect[0]), rect[3]];
                a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
            }
            Self::Line(line) => {
                let poly = Poly::new(vec![v(rect[0], rect[1]), v(rect[2], rect[1]), v(rect[2], rect[3]), v(rect[0], rect[3])]);
                line_intersects_poly(g, line, &poly)
            }
        }
    }
}

pub fn vec_from_json(value: &Value) -> Result<V> {
    let a = value.as_array().filter(|a| a.len() == 2).context("expected a 2-element vector")?;
    let x = a[0].as_f64().context("vector x must be a number")? as f32;
    let y = a[1].as_f64().context("vector y must be a number")? as f32;
    if !x.is_finite() || !y.is_finite() { bail!("vector must be finite"); }
    Ok(v(x, y))
}
pub fn vec_to_json(p: V) -> Value { json!([p.x, p.y]) }

/// Vanilla `jsonToPolyF`.
pub fn poly_from_json(value: &Value) -> Result<Poly> {
    let points = value.as_array().context("polygon must be an array")?;
    if points.len() > 1024 { bail!("polygon has too many vertexes"); }
    let mut poly = Poly::new(points.iter().map(vec_from_json).collect::<Result<_>>()?);
    // Vanilla fixInsideOutPoly.
    if poly.sides() > 2 && cross(poly.side(1).diff(), poly.side(0).diff()) > 0.0 {
        poly.vertexes.reverse();
    }
    Ok(poly)
}
pub fn poly_to_json(p: &Poly) -> Value { Value::Array(p.vertexes.iter().copied().map(vec_to_json).collect()) }
/// Vanilla `jsonToLine2F`: [[x1,y1],[x2,y2]].
pub fn line_from_json(value: &Value) -> Result<Line2> {
    let a = value.as_array().filter(|a| a.len() == 2).context("line must be [[x,y],[x,y]]")?;
    Ok(Line2::new(vec_from_json(&a[0])?, vec_from_json(&a[1])?))
}
pub fn line_to_json(l: &Line2) -> Value { json!([vec_to_json(l.min), vec_to_json(l.max)]) }
