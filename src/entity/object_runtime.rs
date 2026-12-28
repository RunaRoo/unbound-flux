//! Shared base-`Object` runtime state translated from `Object`.
//!
//! Placement/persistence remains owned by `item::ObjectService`; this module
//! owns per-tick behavior that belongs to the Entity layer: frame/image-key
//! animation and generic `InteractiveEntity` fallback semantics.

use crate::{
    entity::{EntityInteractionAction, EntityModApiDescriptor},
    world::tile_protocol::TileLayer,
};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

fn initial_frame() -> i32 { -1 }


#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectAnchor {
    pub layer: TileLayer,
    pub position: [i32; 2],
    pub require_tilled: bool,
    pub require_soil: bool,
    pub material: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectAnimationRuntime {
    pub frames: u32,
    pub animation_cycle: f32,
    #[serde(skip, default)]
    pub animation_timer: f32,
    #[serde(skip, default = "initial_frame")]
    pub current_frame: i32,
}

impl Default for ObjectAnimationRuntime {
    fn default() -> Self {
        Self { frames: 1, animation_cycle: 1.0, animation_timer: 0.0, current_frame: -1 }
    }
}

impl ObjectAnimationRuntime {
    pub fn new(frames: u32, animation_cycle: f32) -> Result<Self> {
        if frames == 0 { bail!("Object orientation frames must be at least one"); }
        if !animation_cycle.is_finite() || animation_cycle <= 0.0 {
            bail!("Object orientation animationCycle must be finite and positive");
        }
        Ok(Self { frames, animation_cycle, ..Self::default() })
    }

    /// Literal `Object::update` frame calculation. Returns the new `frame`
    /// image-key value only when the NetElement map must change.
    pub fn tick(&mut self, dt: f32) -> Result<Option<Arc<str>>> {
        if !dt.is_finite() || dt < 0.0 { bail!("Object animation dt must be finite and non-negative"); }
        let frame = ((self.animation_timer / self.animation_cycle * self.frames as f32).floor() as i32)
            .clamp(0, self.frames.saturating_sub(1) as i32);
        let changed = self.current_frame != frame;
        if changed { self.current_frame = frame; }
        self.animation_timer = (self.animation_timer + dt) % self.animation_cycle;
        Ok(changed.then(|| Arc::from(frame.to_string())))
    }

    pub fn needs_continuous_tick(&self) -> bool { self.frames > 1 }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaseObjectRuntime {
    #[serde(default)]
    pub animation: ObjectAnimationRuntime,
    #[serde(default)]
    pub interaction: Option<EntityInteractionAction>,
    #[serde(default)]
    pub mod_api: EntityModApiDescriptor,
    /// ObjectConfig `smashable` / `health` / `damageMaterialKind` and the
    /// live `m_health` NetElement (not part of Object::diskStore).
    #[serde(skip, default)]
    pub combat: ObjectCombatRuntime,
}

impl Default for BaseObjectRuntime {
    fn default() -> Self {
        Self {
            animation: ObjectAnimationRuntime::default(),
            interaction: None,
            mod_api: EntityModApiDescriptor::default(),
            combat: ObjectCombatRuntime::default(),
        }
    }
}

/// `Object` damage state (Object `queryHit` / `applyDamage`,
/// ObjectDatabase `smashable`, `health`, `damageMaterialKind`).
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectCombatRuntime {
    /// `ObjectConfig::smashable` (forced false by config `unbreakable`).
    pub smashable: bool,
    /// `ObjectConfig::damageMaterialKind`, default "solid".
    pub damage_material_kind: Arc<str>,
    /// `m_health`, initialised from `ObjectConfig::health` (default 1).
    pub health: f32,
    /// `ObjectConfig::damageTeam`, else Environment.
    pub team: crate::combat::EntityDamageTeam,
}

impl Default for ObjectCombatRuntime {
    fn default() -> Self {
        Self {
            smashable: false,
            damage_material_kind: Arc::from("solid"),
            health: 1.0,
            team: crate::combat::EntityDamageTeam { team_type: crate::combat::TeamType::Environment, team: 0 },
        }
    }
}

/// Result of `Object::applyDamage`: the single DamageNotification fields.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ObjectDamageResult {
    pub health_lost: f32,
    pub health: f32,
    pub killed: bool,
}

impl ObjectCombatRuntime {
    /// Port of `Object::applyDamage`. Vanilla does
    /// no range check: a negative `damage` raises health.
    pub fn apply_damage(&mut self, damage: f32) -> Option<ObjectDamageResult> {
        if !self.smashable || self.health <= 0.0 || !damage.is_finite() {
            return None;
        }
        let dmg = self.health.min(damage);
        self.health -= dmg;
        Some(ObjectDamageResult { health_lost: dmg, health: self.health, killed: self.health <= 0.0 })
    }

    /// `Object::queryHit` prefilter, without the
    /// geometric test.
    pub fn hittable(&self, unbreakable: bool) -> bool {
        self.smashable && self.health > 0.0 && !unbreakable
    }
}

/// `Object::volume`: the orientation bound box of the
/// spaces with its max corner extended by one tile, in tile-relative space.
pub fn object_volume(spaces: &[[i32; 2]]) -> [f32; 4] {
    let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
        spaces.iter().map(|s| s[0]).min(),
        spaces.iter().map(|s| s[1]).min(),
        spaces.iter().map(|s| s[0]).max(),
        spaces.iter().map(|s| s[1]).max(),
    ) else {
        return [0.0, 0.0, 1.0, 1.0];
    };
    [x0 as f32, y0 as f32, x1 as f32 + 1.0, y1 as f32 + 1.0]
}

impl BaseObjectRuntime {
    pub fn tick_animation(&mut self, dt: f32, image_keys: &mut BTreeMap<Arc<str>, Arc<str>>) -> Result<Option<(Arc<str>, Arc<str>)>> {
        let Some(value) = self.animation.tick(dt)? else { return Ok(None); };
        let key = Arc::<str>::from("frame");
        image_keys.insert(key.clone(), value.clone());
        Ok(Some((key, value)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_animation_publishes_first_frame_then_cycles() {
        let mut animation = ObjectAnimationRuntime::new(2, 1.0).unwrap();
        assert_eq!(animation.tick(1.0 / 60.0).unwrap().as_deref(), Some("0"));
        assert!(animation.tick(0.40).unwrap().is_none());
        // Object::update selects the frame before incrementing the timer.
        assert!(animation.tick(0.10).unwrap().is_none());
        assert_eq!(animation.tick(0.0).unwrap().as_deref(), Some("1"));
    }

    #[test]
    fn object_apply_damage_clamps_to_health_and_kills_like_vanilla() {
        let mut combat = ObjectCombatRuntime { smashable: true, health: 5.0, ..Default::default() };
        let hit = combat.apply_damage(3.0).unwrap();
        assert_eq!((hit.health_lost, hit.health, hit.killed), (3.0, 2.0, false));
        let kill = combat.apply_damage(10.0).unwrap();
        assert_eq!((kill.health_lost, kill.health, kill.killed), (2.0, 0.0, true));
        assert!(combat.apply_damage(1.0).is_none());
        let mut heal = ObjectCombatRuntime { smashable: true, health: 5.0, ..Default::default() };
        assert_eq!(heal.apply_damage(-2.0).unwrap().health, 7.0);
        assert!(ObjectCombatRuntime::default().apply_damage(1.0).is_none());
        assert_eq!(object_volume(&[[0, 0], [1, 0], [0, 1], [1, 1]]), [0.0, 0.0, 2.0, 2.0]);
    }
}
