//! World environment as seen by server-master actors:
//! - `LoungeableObject::loungeAnchor` (sit positions of loungeable Objects),
//! - `StatusEffectEntity` areas of Objects (`statusEffects` +
//!   `statusEffectArea` / volume),
//! - world `environmentStatusEffects` and weather status effects
//!   (`WorldServer::weatherStatusEffects` / `exposedToWeather`).
//!
//! All of it is compiled from Object / world / weather assets; nothing is
//! special-cased per Object or effect, so modded loungeables and effect
//! Objects work the same way.

use super::physics::{EntityAnchor, PolyF, RectF};
use super::status::{EphemeralStatusEffect, PersistentStatusEffect};
use anyhow::{Context, Result, bail};
use serde_json::Value as JsonValue;
use std::{collections::BTreeMap, sync::Arc};

/// `LoungeOrientationNames`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoungeOrientation { None, Sit, Lay, Stand }

impl LoungeOrientation {
    /// `LoungeOrientationNames` (EnumMap: case-insensitive).
    pub fn parse(name: &str) -> Result<Self> {
        Ok(match name.to_ascii_lowercase().as_str() {
            "none" => Self::None,
            "sit" => Self::Sit,
            "lay" => Self::Lay,
            "stand" => Self::Stand,
            other => bail!("unknown sitOrientation '{other}'"),
        })
    }
}

/// Vanilla `LoungeAnchor` (server-relevant members).
#[derive(Debug, Clone, PartialEq)]
pub struct LoungeAnchor {
    pub anchor: EntityAnchor,
    pub orientation: LoungeOrientation,
    pub controllable: bool,
    pub status_effects: Arc<[PersistentStatusEffect]>,
    pub effect_emitters: Arc<[String]>,
    pub emote: Option<String>,
    pub dance: Option<String>,
}

/// Environment-relevant data of one placed Object.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ObjectEnvironment {
    /// World-space `statusEffectArea` (or volume) when the Object has
    /// `statusEffects`.
    pub status_area: Option<PolyF>,
    pub status_effects: Arc<[PersistentStatusEffect]>,
    /// `LoungeableObject` anchors, by position index.
    pub lounge_anchors: Vec<LoungeAnchor>,
}

impl ObjectEnvironment {
    pub fn is_empty(&self) -> bool { self.status_area.is_none() && self.lounge_anchors.is_empty() }
}

fn vec2(value: &JsonValue, what: &str) -> Result<[f32; 2]> {
    super::physics::poly::v2_from_json(value, what)
}

/// Compile an Object's environment data. `config` is the merged
/// configuration (`configValue`: parameters over config), `position` the
/// tile position, `spaces` the current orientation spaces.
pub fn compile_object_environment(
    config: &JsonValue,
    position: [i32; 2],
    direction_right: bool,
    spaces: &[[i32; 2]],
    orientation_index: Option<usize>,
) -> Result<ObjectEnvironment> {
    let origin = [position[0] as f32, position[1] as f32];
    // Object::volume: orientation bound box with max + 1.
    let volume = match (
        spaces.iter().map(|s| s[0]).min(), spaces.iter().map(|s| s[1]).min(),
        spaces.iter().map(|s| s[0]).max(), spaces.iter().map(|s| s[1]).max(),
    ) {
        (Some(x0), Some(y0), Some(x1), Some(y1)) => RectF::new(x0 as f32, y0 as f32, x1 as f32 + 1.0, y1 as f32 + 1.0),
        _ => RectF::new(0.0, 0.0, 1.0, 1.0),
    };
    let orientation = orientation_index.and_then(|index| crate::item::object::object_orientation(config, index));

    let mut environment = ObjectEnvironment::default();

    // StatusEffectEntity: ObjectConfig::statusEffects + statusEffectArea.
    let effects = config.get("statusEffects").and_then(JsonValue::as_array).map(|list| {
        list.iter().map(PersistentStatusEffect::from_json).collect::<Result<Vec<_>>>()
    }).transpose().context("Object statusEffects")?.unwrap_or_default();
    if !effects.is_empty() {
        // merged configs carry the orientation keys at top level too.
        let area_config = orientation.as_ref().and_then(|o| o.get("statusEffectArea"))
            .or_else(|| config.get("statusEffectArea"));
        let mut area = match area_config {
            Some(value) => PolyF::from_json(value, "statusEffectArea")?,
            None => PolyF::from_rect(&volume),
        };
        area.translate(origin);
        environment.status_area = Some(area);
        environment.status_effects = effects.into();
    }

    // LoungeableObject::setOrientationIndex / loungeAnchor.
    if config.get("objectType").and_then(JsonValue::as_str) == Some("loungeable") {
        const TILE_PIXELS: f32 = 8.0;
        let sit_positions: Vec<[f32; 2]> = if let Some(p) = config.get("sitPosition").filter(|v| !v.is_null()) {
            let p = vec2(p, "sitPosition")?;
            vec![[p[0] / TILE_PIXELS, p[1] / TILE_PIXELS]]
        } else if let Some(list) = config.get("sitPositions").and_then(JsonValue::as_array) {
            list.iter().map(|p| vec2(p, "sitPositions").map(|p| [p[0] / TILE_PIXELS, p[1] / TILE_PIXELS]))
                .collect::<Result<_>>()?
        } else {
            Vec::new()
        };
        let flip = config.get("sitFlipDirection").and_then(JsonValue::as_bool).unwrap_or(false);
        let orientation = LoungeOrientation::parse(config.get("sitOrientation").and_then(JsonValue::as_str).unwrap_or("sit"))?;
        let angle = config.get("sitAngle").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32 * std::f32::consts::PI / 180.0;
        let status_effects: Arc<[PersistentStatusEffect]> = config.get("sitStatusEffects").and_then(JsonValue::as_array)
            .map(|list| list.iter().map(PersistentStatusEffect::from_json).collect::<Result<Vec<_>>>())
            .transpose().context("sitStatusEffects")?.unwrap_or_default().into();
        let mut emitters: Vec<String> = config.get("sitEffectEmitters").and_then(JsonValue::as_array)
            .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default();
        emitters.sort();
        emitters.dedup();
        let emitters: Arc<[String]> = emitters.into();
        let text = |key: &str| config.get(key).and_then(JsonValue::as_str).map(str::to_owned);
        let object_direction: i8 = if direction_right { 1 } else { -1 };
        let direction = if flip { -object_direction } else { object_direction };
        for sit in sit_positions {
            let mut p = sit;
            if direction < 0 { p[0] = -p[0]; }
            let p = [p[0] + origin[0], p[1] + origin[1]];
            environment.lounge_anchors.push(LoungeAnchor {
                anchor: EntityAnchor {
                    position: p,
                    exit_bottom_position: Some([p[0], origin[1] + volume.y_min()]),
                    direction,
                    angle: if direction < 0 { -angle } else { angle },
                },
                orientation,
                controllable: false,
                status_effects: status_effects.clone(),
                effect_emitters: emitters.clone(),
                emote: text("sitEmote"),
                dance: text("sitDance"),
            });
        }
    }
    Ok(environment)
}

/// Per-tick environment view shared with every actor tick and script.
#[derive(Debug, Clone, Default)]
pub struct WorldEnvironment {
    /// `WorldTemplate::environmentStatusEffects`.
    pub environment_status_effects: Arc<[String]>,
    /// `ServerWeather::statusEffects` (only at full intensity).
    pub weather_status_effects: Arc<[String]>,
    /// `ServerWeather::wind` (wind times intensity).
    pub weather_wind: f32,
    /// `/weather.config` weatherRayCheckDistance / weatherRayCheckWindInfluence.
    pub weather_ray_distance: f32,
    pub weather_ray_wind_influence: f32,
    /// Objects with status effect areas or lounge anchors, by entity id.
    pub objects: BTreeMap<i32, Arc<ObjectEnvironment>>,
    /// `Vehicle::loungeAnchor` of every vehicle, by entity id and position
    /// index (`None` while a position is disabled).
    pub vehicle_anchors: BTreeMap<i32, Arc<[Option<LoungeAnchor>]>>,
    /// Server-master entities anchored to an entity: anchorable id ->
    /// (lounger id, position index).
    pub lounging: BTreeMap<i32, Vec<(i32, usize)>>,
    /// Client monitoring windows (`WorldClientState::window().padded(border)`)
    /// for WorldServer::isVisibleToPlayer.
    pub client_windows: Vec<[i32; 4]>,
}

impl WorldEnvironment {
    /// `AnchorableEntity::anchor` for a lounge anchor.
    pub fn lounge_anchor(&self, entity_id: i32, index: usize) -> Option<&LoungeAnchor> {
        match self.objects.get(&entity_id) {
            Some(object) => object.lounge_anchors.get(index),
            None => self.vehicle_anchors.get(&entity_id)?.get(index)?.as_ref(),
        }
    }

    /// `LoungeableEntity::entitiesLoungingIn`.
    pub fn entities_lounging_in(&self, entity_id: i32, index: usize) -> impl Iterator<Item = i32> + '_ {
        self.lounging.get(&entity_id).into_iter().flatten().filter(move |(_, i)| *i == index).map(|(id, _)| *id)
    }
}

/// Result of the StatusController environment phase for one actor.
#[derive(Debug, Clone, Default)]
pub struct StatusEnvironmentSample {
    pub entities: Vec<PersistentStatusEffect>,
    /// `None` when `appliesEnvironmentStatusEffects` is off (category untouched).
    pub environment: Option<Vec<PersistentStatusEffect>>,
    pub weather: Vec<EphemeralStatusEffect>,
}
