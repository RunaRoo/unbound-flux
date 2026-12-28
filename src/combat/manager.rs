//! Server-side Vanilla `DamageManager`.
//!
//! The World owner builds one `Combatant` per entity that can deal or receive
//! damage this tick, then `update` produces the hit/damage requests the server
//! is authoritative for. Applying them (Lua status scripts, notifications) is
//! the World's job, exactly as `pushRemoteHitRequest` /
//! `pushRemoteDamageRequest` call into the entities in Vanilla.
use super::geometry::{self as geo, DamageAreaBox, Poly, V};
use super::source::{DamageArea, DamageSource};
use super::team::EntityDamageTeam;
use crate::game::WorldGeometry;
use crate::network::protocol::{DamageRequest, DamageType, HitType};
use std::collections::HashMap;

pub const SERVER_CONNECTION: u16 = 0;
/// Vanilla `DamageManager::update`: `DefaultDamageTimeout`.
pub const DEFAULT_DAMAGE_TIMEOUT: f32 = 1.0;

#[derive(Debug, Clone)]
pub struct Combatant {
    pub id: i32,
    /// Vanilla `connectionForEntity`.
    pub owner: u16,
    pub master_only: bool,
    pub position: V,
    pub team: EntityDamageTeam,
    /// Vanilla `Entity::metaBoundBox` (relative to position).
    pub meta_bound_box: [f32; 4],
    /// Vanilla `Entity::hitPoly` (world space).
    pub hit_poly: Option<Poly>,
    /// `ToolUser::queryShieldHit` polygons, already in world space.
    /// NPC queryHit checks these before its collision body.
    pub shield_polys: Vec<Poly>,
    /// `false` where the entity's `queryHit` returns nothing regardless of
    /// geometry (e.g. Monster knocked out or `invulnerable` stat positive).
    pub hittable: bool,
    /// Vanilla `Entity::damageSources` (relative to the entity unless
    /// `trackSourceEntity` is false).
    pub damage_sources: Vec<DamageSource>,
}

impl Combatant {
    /// The meta bound box in world coordinates.
    pub fn meta_box(&self) -> [f32; 4] {
        let m = self.meta_bound_box;
        [self.position.x + m[0], self.position.y + m[1], self.position.x + m[2], self.position.y + m[3]]
    }
}

#[derive(Debug, Clone, PartialEq)]
enum TimeoutGroup { Entity(i32), Group(String) }

#[derive(Debug, Clone)]
struct DamageEvent { group: TimeoutGroup, timeout: f32 }

/// One hit the server is authoritative for (`addHitRequest`, plus
/// `addDamageRequest` when `apply_damage`).
#[derive(Debug, Clone)]
pub struct AuthoritativeHit {
    pub causing_entity_id: i32,
    pub target_entity_id: i32,
    pub request: DamageRequest,
    pub apply_damage: bool,
}

#[derive(Debug, Default)]
pub struct DamageManager {
    recent: HashMap<i32, Vec<DamageEvent>>,
}

impl DamageManager {
    pub fn new() -> Self { Self::default() }

    /// Vanilla `DamageManager::isAuthoritative` with `m_connectionId` = server.
    fn is_authoritative(causing: &Combatant, target: &Combatant) -> bool {
        let (c, t) = (causing.owner, target.owner);
        if causing.master_only || target.master_only { return true; }
        if c == SERVER_CONNECTION && t == SERVER_CONNECTION { return true; }
        if c != SERVER_CONNECTION && t != SERVER_CONNECTION && c != t { return true; }
        if t == SERVER_CONNECTION { return c == SERVER_CONNECTION; }
        t == SERVER_CONNECTION
    }

    /// Vanilla `DamageManager::update` (server half). `dt` is WorldTimestep.
    /// `exists` reports whether an entity id is still in the World;
    /// `line_tile_collision(a, b)` is `World::lineTileCollision`.
    pub fn update(
        &mut self,
        g: WorldGeometry,
        dt: f32,
        combatants: &[Combatant],
        exists: impl Fn(i32) -> bool,
        mut line_tile_collision: impl FnMut(V, V) -> bool,
    ) -> Vec<AuthoritativeHit> {
        self.recent.retain(|_, events| {
            events.retain_mut(|event| {
                event.timeout -= dt;
                let gone = matches!(event.group, TimeoutGroup::Entity(id) if !exists(id));
                !(event.timeout <= 0.0 || gone)
            });
            !events.is_empty()
        });

        let by_id: HashMap<i32, &Combatant> = combatants.iter().map(|c| (c.id, c)).collect();
        let grid = super::spatial::SpatialGrid::new(g, combatants.iter().map(|c| Some(c.meta_box())));
        let mut hits = Vec::new();
        for causing in combatants.iter().filter(|c| !c.damage_sources.is_empty()) {
            for source in &causing.damage_sources {
                let mut source = source.clone();
                if source.track_source_entity { source.translate(causing.position); }
                for (target_id, hit_type) in query_hit(g, &source, causing.id, combatants, &grid, &by_id, &mut line_tile_collision) {
                    let Some(target) = by_id.get(&target_id) else { continue; };
                    if !Self::is_authoritative(causing, target) { continue; }
                    let events = self.recent.entry(target_id).or_default();
                    let allow = !events.iter().any(|event| match &source.damage_repeat_group {
                        Some(group) => event.group == TimeoutGroup::Group(group.clone()),
                        None => event.group == TimeoutGroup::Entity(causing.id),
                    });
                    if !allow { continue; }
                    let timeout = source.damage_repeat_timeout.unwrap_or(DEFAULT_DAMAGE_TIMEOUT);
                    events.push(DamageEvent {
                        group: match &source.damage_repeat_group {
                            Some(group) => TimeoutGroup::Group(group.clone()),
                            None => TimeoutGroup::Entity(causing.id),
                        },
                        timeout,
                    });
                    hits.push(AuthoritativeHit {
                        causing_entity_id: causing.id,
                        target_entity_id: target_id,
                        request: source.request(hit_type, g, target.position),
                        apply_damage: source.damage_type != DamageType::NoDamage,
                    });
                }
            }
        }
        hits
    }
}

/// Vanilla `DamageManager::queryHit` + `Monster::queryHit`.
fn query_hit(
    g: WorldGeometry,
    source: &DamageSource,
    causing_id: i32,
    combatants: &[Combatant],
    grid: &super::spatial::SpatialGrid,
    by_id: &HashMap<i32, &Combatant>,
    line_tile_collision: &mut impl FnMut(V, V) -> bool,
) -> Vec<(i32, HitType)> {
    let area = source.area_box();
    let mut result = Vec::new();
    let Some(query) = area.bounds() else { return result; };
    for target in grid.query(query).into_iter().map(|index| &combatants[index]) {
        // World::forEachEntity(boundBox) / forEachEntityLine prefilter.
        let meta = target.meta_box();
        if !area.touches(g, meta) { continue; }
        if target.id == causing_id { continue; }
        if !source.team.can_damage(target.team, target.id == source.source_entity_id) { continue; }
        if source.ray_check {
            match &source.damage_area {
                DamageArea::Poly(poly) => {
                    if let (Some(source_entity), Some(bounds)) = (by_id.get(&source.source_entity_id), poly.bound_box()) {
                        if let Some(overlap) = geo::rect_overlap(g, meta, bounds) {
                            let center = geo::v((overlap[0] + overlap[2]) * 0.5, (overlap[1] + overlap[3]) * 0.5);
                            if line_tile_collision(center, source_entity.position) { continue; }
                        }
                    }
                }
                DamageArea::Line(line) => {
                    if let Some(hit_poly) = &target.hit_poly {
                        if let Some(point) = geo::line_intersects_poly_at(g, line, hit_poly) {
                            if line_tile_collision(line.min, point) { continue; }
                        }
                    }
                }
            }
        }
        if !target.hittable { continue; }
        // Vanilla: Npc::queryHit -> ToolUser::queryShieldHit, before the
        // body test. A shield can intercept an attack outside the body.
        if target.shield_polys.iter().any(|poly| source.intersects_with_poly(g, poly)) {
            result.push((target.id, HitType::ShieldHit));
            continue;
        }
        if let Some(hit_poly) = &target.hit_poly {
            if source.intersects_with_poly(g, hit_poly) {
                result.push((target.id, HitType::Hit));
            }
        }
    }
    result
}

impl DamageSource {
    pub(crate) fn area_box(&self) -> DamageAreaBox {
        match &self.damage_area {
            DamageArea::Poly(p) => DamageAreaBox::Rect(p.bound_box()),
            DamageArea::Line(l) => DamageAreaBox::Line(*l),
        }
    }

    /// `area_box` of this source moved by `offset` (a source that tracks its
    /// entity), without copying the source.
    pub(crate) fn area_box_at(&self, offset: crate::combat::geometry::V) -> DamageAreaBox {
        match &self.damage_area {
            DamageArea::Poly(p) => DamageAreaBox::Rect(p.bound_box().map(|b| [b[0] + offset.x, b[1] + offset.y, b[2] + offset.x, b[3] + offset.y])),
            DamageArea::Line(l) => DamageAreaBox::Line(l.translated(offset)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::team::TeamType;
    use serde_json::json;

    fn actor(id: i32) -> Combatant {
        Combatant { id, owner: SERVER_CONNECTION, master_only: false, position: geo::v(0.0, 0.0),
            team: EntityDamageTeam::new(TeamType::Friendly, 0), meta_bound_box: [-4.0, -4.0, 4.0, 4.0],
            hit_poly: Some(rect(-0.5, -0.5, 0.5, 0.5)), shield_polys: Vec::new(), hittable: true,
            damage_sources: Vec::new() }
    }
    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Poly {
        Poly::new(vec![geo::v(x0, y0), geo::v(x1, y0), geo::v(x1, y1), geo::v(x0, y1)])
    }
    fn attack() -> Combatant {
        let mut actor = actor(1);
        actor.damage_sources.push(DamageSource::from_json(&json!({"damage":20,
            "poly":[[1.5,-0.2],[2.5,-0.2],[2.5,0.2],[1.5,0.2]],
            "teamType":"enemy","sourceEntityId":1})).unwrap());
        actor
    }

    #[test]
    fn shields_intercept_outside_the_body_and_obey_repeat_timeout() {
        // Vanilla: Npc::queryHit checks ToolUser before collisionBody.
        let source = attack();
        let mut target = actor(2);
        target.shield_polys.push(rect(1.0, -1.0, 2.0, 1.0));
        let mut manager = DamageManager::new();
        let g = WorldGeometry::new(64, 64);
        let hits = manager.update(g, 0.0, &[source.clone(), target.clone()], |_| true, |_, _| false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].request.hit_type, HitType::ShieldHit);
        assert!(hits[0].apply_damage); // Status Lua decides shield absorption.
        assert_eq!(hits[0].request.damage, 20.0);
        assert!(manager.update(g, 0.5, &[source.clone(), target.clone()], |_| true, |_, _| false).is_empty());
        assert_eq!(manager.update(g, 0.5, &[source.clone(), target.clone()], |_| true, |_, _| false).len(), 1);
        target.shield_polys.clear();
        assert!(DamageManager::new().update(g, 0.0, &[source, target], |_| true, |_, _| false).is_empty());
    }

    #[test]
    fn invulnerability_teams_and_ray_checks_precede_shield_hits() {
        let mut source = attack();
        let mut target = actor(2);
        target.shield_polys.push(rect(-3.0, -1.0, 3.0, 1.0));
        let g = WorldGeometry::new(64, 64);
        let hits = |s: Combatant, t: Combatant, blocked| DamageManager::new()
            .update(g, 0.0, &[s, t], |_| true, |_, _| blocked);
        target.hittable = false;
        assert!(hits(source.clone(), target.clone(), false).is_empty());
        target.hittable = true;
        source.damage_sources[0].team = target.team;
        assert!(hits(source.clone(), target.clone(), false).is_empty());
        source.damage_sources[0].team = EntityDamageTeam::new(TeamType::Enemy, 0);
        source.damage_sources[0].damage_area = DamageArea::Line(geo::Line2::new(geo::v(3.0, 0.0), geo::v(0.0, 0.0)));
        source.damage_sources[0].ray_check = true;
        assert!(hits(source.clone(), target.clone(), true).is_empty());
        assert_eq!(hits(source, target, false)[0].request.hit_type, HitType::ShieldHit);
    }

    #[test]
    fn authority_matrix_matches_vanilla_damage_manager() {
        // Rows: source server/client1/client2. Columns: target likewise.
        let expected = [[true, false, false], [false, false, true], [false, true, false]];
        for source in 0..3 {
            for target in 0..3 {
                let mut a = actor(1); a.owner = source as u16;
                let mut b = actor(2); b.owner = target as u16;
                assert_eq!(DamageManager::is_authoritative(&a, &b), expected[source][target]);
                a.master_only = true;
                assert!(DamageManager::is_authoritative(&a, &b));
                a.master_only = false; b.master_only = true;
                assert!(DamageManager::is_authoritative(&a, &b));
            }
        }
    }
}
