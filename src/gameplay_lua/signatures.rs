//! The argument types of Vanilla's callbacks, checked and converted in one
//! place before a callback runs, so every callback gets clean arguments and
//! refuses what Vanilla refuses.

use crate::assets::star_json::non_finite_from_json;
use crate::starbound_lua::convert;
use anyhow::{bail, Result};
use serde_json::Value as JsonValue;
use std::{borrow::Cow, collections::HashMap, sync::OnceLock};

/// What to do with a call once its arguments are converted.
pub enum Call<'a> {
    Run(Cow<'a, [JsonValue]>),
    /// Answered without running the callback.
    Answer(JsonValue),
}

/// Converts `args` as the `LuaConverter`s of the callback's parameters do.
pub fn convert<'a>(qualified: &str, args: &'a [JsonValue]) -> Result<Call<'a>> {
    static TABLE: OnceLock<HashMap<&'static str, Vec<Parameter>>> = OnceLock::new();
    let table = TABLE.get_or_init(|| SIGNATURES.iter().map(|(name, types)| (*name, types.split(' ').map(Parameter::parse).collect())).collect());
    let Some(parameters) = table.get(qualified) else { return Ok(Call::Run(Cow::Borrowed(args))) };
    let mut converted = Cow::Borrowed(args);
    let mut non_finite = false;
    for (index, parameter) in parameters.iter().enumerate() {
        let value = args.get(index).unwrap_or(&JsonValue::Null);
        if value.is_null() && parameter.optional { continue; }
        match parameter.convert(value, &mut non_finite) {
            Some(Cow::Borrowed(_)) => {}
            Some(Cow::Owned(new)) => {
                let list = converted.to_mut();
                if list.len() <= index { list.resize(index + 1, JsonValue::Null); }
                list[index] = new;
            }
            None => bail!("{qualified}: Error converting LuaValue to type '{}' in argument {}", parameter.name(), index + 1),
        }
        // RectF::null(): it holds nothing.
        if value.is_null() && parameter.kind == Kind::Rect {
            return Ok(Call::Answer(match qualified {
                "world.regionActive" => JsonValue::Bool(true),
                "world.isPlayerModified" | "world.isVisibleToPlayer" | "world.rectCollision" | "world.rectTileCollision" => JsonValue::Bool(false),
                _ => return Ok(Call::Run(converted)),
            }));
        }
    }
    // Vanilla stores a NaN and loses the entity; the setter does nothing here.
    if non_finite && (qualified.starts_with("mcontroller.") || qualified.starts_with("projectile.")) {
        return Ok(Call::Answer(JsonValue::Null));
    }
    Ok(Call::Run(converted))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind { Any, Text, Bool, Integer, Float, Vec2, Rect, Points, JsonArray, JsonObject, Texts, Table, TextMap, Movement }

struct Parameter { kind: Kind, optional: bool }

impl Parameter {
    fn parse(code: &str) -> Self {
        let kind = match code.as_bytes()[0] {
            b's' => Kind::Text, b'b' => Kind::Bool, b'i' => Kind::Integer, b'f' => Kind::Float, b'v' => Kind::Vec2,
            b'r' => Kind::Rect, b'p' => Kind::Points, b'l' => Kind::JsonArray, b'o' => Kind::JsonObject, b'S' => Kind::Texts,
            b't' => Kind::Table, b'N' => Kind::TextMap, b'm' => Kind::Movement, _ => Kind::Any,
        };
        Self { kind, optional: code.ends_with('?') || kind == Kind::Any }
    }

    fn name(&self) -> &'static str {
        match self.kind {
            Kind::Any => "any", Kind::Text => "String", Kind::Bool => "bool", Kind::Integer => "int", Kind::Float => "float",
            Kind::Vec2 => "Vec2", Kind::Rect => "Rect", Kind::Points => "Polygon", Kind::JsonArray => "JsonArray",
            Kind::JsonObject => "JsonObject", Kind::Texts => "StringList", Kind::Table => "List", Kind::TextMap => "StringMap",
            Kind::Movement => "ActorMovementParameters",
        }
    }

    fn convert<'v>(&self, value: &'v JsonValue, non_finite: &mut bool) -> Option<Cow<'v, JsonValue>> {
        let same = Cow::Borrowed(value);
        Some(match self.kind {
            Kind::Any => same,
            Kind::Text => text(value)?,
            Kind::Bool if value.is_boolean() => same,
            Kind::Bool => Cow::Owned(JsonValue::Bool(convert::boolean(Some(value)))),
            Kind::Integer if value.is_i64() => same,
            Kind::Integer => Cow::Owned(convert::integer(value)?.into()),
            Kind::Float => number(value, non_finite)?,
            Kind::Vec2 => numbers(value, 2, non_finite)?,
            Kind::Rect if value.is_null() => same,
            Kind::Rect => numbers(value, 4, non_finite)?,
            Kind::Points => each(value, |point| numbers(point, 2, non_finite))?,
            Kind::Texts => each(value, text)?,
            Kind::JsonArray | Kind::Table => match value {
                JsonValue::Array(_) => same,
                JsonValue::Object(map) if map.is_empty() => Cow::Owned(JsonValue::Array(Vec::new())),
                JsonValue::Object(_) if self.kind == Kind::Table => same,
                _ => return None,
            },
            Kind::JsonObject => match value {
                JsonValue::Object(_) => same,
                JsonValue::Array(list) if list.is_empty() => Cow::Owned(JsonValue::Object(Default::default())),
                _ => return None,
            },
            // Read by name: a list has none of them, nil is the empty one.
            Kind::Movement => match value {
                JsonValue::Object(_) => same,
                JsonValue::Null | JsonValue::Array(_) => Cow::Owned(JsonValue::Object(Default::default())),
                _ => return None,
            },
            // The table itself is read, so a remembered null is no entry.
            Kind::TextMap => match value {
                JsonValue::Object(map) if map.values().all(JsonValue::is_string) => same,
                JsonValue::Object(map) => Cow::Owned(JsonValue::Object(map.iter().filter(|(_, value)| !value.is_null())
                    .map(|(key, value)| Some((key.clone(), text(value)?.into_owned()))).collect::<Option<_>>()?)),
                JsonValue::Array(list) => Cow::Owned(JsonValue::Object(list.iter().enumerate().filter(|(_, value)| !value.is_null())
                    .map(|(index, value)| Some(((index + 1).to_string(), text(value)?.into_owned()))).collect::<Option<_>>()?)),
                _ => return None,
            },
        })
    }
}

fn text(value: &JsonValue) -> Option<Cow<'_, JsonValue>> {
    if value.is_string() { return Some(Cow::Borrowed(value)); }
    Some(Cow::Owned(JsonValue::String(convert::text(value)?.into_owned())))
}

fn number<'v>(value: &'v JsonValue, non_finite: &mut bool) -> Option<Cow<'v, JsonValue>> {
    if let JsonValue::Number(number) = value {
        *non_finite |= !non_finite_from_json(number.as_f64()?).is_finite();
        return Some(Cow::Borrowed(value));
    }
    Some(Cow::Owned(convert::float(value)?.into()))
}

/// The first `count` entries of a table; the others are ignored.
fn numbers<'v>(value: &'v JsonValue, count: usize, non_finite: &mut bool) -> Option<Cow<'v, JsonValue>> {
    let mut clean = value.as_array().is_some_and(|list| list.len() == count);
    let mut list = Vec::new();
    for index in 0..count {
        let entry = number(convert::entry(value, index)?, non_finite)?;
        clean &= matches!(entry, Cow::Borrowed(_));
        if !clean {
            if list.is_empty() { list.extend((0..index).filter_map(|before| convert::entry(value, before)).cloned()); }
            list.push(entry.into_owned());
        }
    }
    Some(if clean { Cow::Borrowed(value) } else { Cow::Owned(JsonValue::Array(list)) })
}

/// `LuaContainerConverter`: every value of the table; a null is no entry.
fn each<'v>(value: &'v JsonValue, mut convert: impl FnMut(&'v JsonValue) -> Option<Cow<'v, JsonValue>>) -> Option<Cow<'v, JsonValue>> {
    let (list, is_list): (Vec<_>, bool) = match value {
        JsonValue::Array(list) => (list.iter().filter(|entry| !entry.is_null()).map(&mut convert).collect::<Option<_>>()?, !list.contains(&JsonValue::Null)),
        JsonValue::Object(map) => (map.values().filter(|entry| !entry.is_null()).map(&mut convert).collect::<Option<_>>()?, false),
        _ => return None,
    };
    if is_list && list.iter().all(|entry| matches!(entry, Cow::Borrowed(_))) { return Some(Cow::Borrowed(value)); }
    Some(Cow::Owned(JsonValue::Array(list.into_iter().map(Cow::into_owned).collect())))
}

/// Callback, then its parameters: s String, b bool, i integer, f float,
/// v Vec2, r Rect, p Polygon, l JsonArray, o JsonObject, S StringList, t any
/// list, N StringMap, m movement parameters, x not converted here; `?` Maybe.
/// `mcontroller` covers the plain and the actor controller: the callbacks
/// they share take the same parameters.
const SIGNATURES: &[(&str, &str)] = &[
    ("activeItem.aimAngle", "f v"),
    ("activeItem.aimAngleAndDirection", "f v"),
    ("activeItem.callOtherHandScript", "s"),
    ("activeItem.emote", "s"),
    ("activeItem.handPosition", "v?"),
    ("activeItem.interact", "s x i?"),
    ("activeItem.setArmAngle", "f"),
    ("activeItem.setBackArmFrame", "s?"),
    ("activeItem.setCameraFocusEntity", "i?"),
    ("activeItem.setCursor", "s?"),
    ("activeItem.setDamageSources", "l?"),
    ("activeItem.setFacingDirection", "f"),
    ("activeItem.setForceRegions", "l?"),
    ("activeItem.setFrontArmFrame", "s?"),
    ("activeItem.setHoldingItem", "b"),
    ("activeItem.setInstanceValue", "s"),
    ("activeItem.setInventoryIcon", "s"),
    ("activeItem.setItemDamageSources", "l?"),
    ("activeItem.setItemForceRegions", "l?"),
    ("activeItem.setItemShieldPolys", "t?"),
    ("activeItem.setOutsideOfHand", "b"),
    ("activeItem.setRecoil", "b"),
    ("activeItem.setScriptedAnimationParameter", "s"),
    ("activeItem.setShieldPolys", "t?"),
    ("activeItem.setTwoHandedGrip", "b"),
    ("animator.animationState", "s"),
    ("animator.animationStateProperty", "s s"),
    ("animator.burstParticleEmitter", "s"),
    ("animator.currentRotationAngle", "s"),
    ("animator.hasSound", "s"),
    ("animator.hasTransformationGroup", "s"),
    ("animator.partPoint", "s s"),
    ("animator.partPoly", "s s"),
    ("animator.partProperty", "s s"),
    ("animator.playSound", "s i?"),
    ("animator.resetTransformationGroup", "s"),
    ("animator.rotateGroup", "s f b"),
    ("animator.rotateTransformationGroup", "s f v?"),
    ("animator.scaleTransformationGroup", "s x v?"),
    ("animator.setAnimationRate", "f"),
    ("animator.setAnimationState", "s s b"),
    ("animator.setEffectActive", "s b"),
    ("animator.setFlipped", "b f?"),
    ("animator.setGlobalTag", "s s"),
    ("animator.setLightActive", "s b"),
    ("animator.setLightColor", "s"),
    ("animator.setLightPointAngle", "s f"),
    ("animator.setLightPosition", "s v"),
    ("animator.setPartTag", "s s s"),
    ("animator.setParticleEmitterActive", "s b"),
    ("animator.setParticleEmitterBurstCount", "s i"),
    ("animator.setParticleEmitterEmissionRate", "s f"),
    ("animator.setParticleEmitterOffsetRegion", "s r"),
    ("animator.setSoundPitch", "s f f?"),
    ("animator.setSoundPool", "s S"),
    ("animator.setSoundPosition", "s v"),
    ("animator.setSoundVolume", "s f f?"),
    ("animator.stopAllSounds", "s f?"),
    ("animator.transformPoint", "v s"),
    ("animator.transformPoly", "p s"),
    ("animator.transformTransformationGroup", "s f f f f f f"),
    ("animator.translateTransformationGroup", "s v"),
    ("behavior.behavior", "x o x"),
    ("config.getParameter", "s"),
    ("effect.addStatModifierGroup", "t"),
    ("effect.getParameter", "s"),
    ("effect.modifyDuration", "f"),
    ("effect.removeStatModifierGroup", "i"),
    ("effect.setParentDirectives", "s?"),
    ("effect.setStatModifierGroup", "i t"),
    ("entity.distanceToEntity", "i"),
    ("entity.entityInSight", "i"),
    ("entity.isValidTarget", "i"),
    ("item.consume", "i"),
    ("item.hasItemTag", "s"),
    ("item.matches", "x b?"),
    ("item.setCount", "i"),
    ("mcontroller.accelerate", "v"),
    ("mcontroller.addMomentum", "v"),
    ("mcontroller.approachVelocity", "v f"),
    ("mcontroller.approachVelocityAlongAngle", "f f f b"),
    ("mcontroller.approachXVelocity", "f f"),
    ("mcontroller.approachYVelocity", "f f"),
    ("mcontroller.atWorldLimit", "b"),
    ("mcontroller.controlAcceleration", "v"),
    ("mcontroller.controlApproachVelocity", "v f"),
    ("mcontroller.controlApproachVelocityAlongAngle", "f f f b"),
    ("mcontroller.controlApproachXVelocity", "f f"),
    ("mcontroller.controlApproachYVelocity", "f f"),
    ("mcontroller.controlFace", "f?"),
    ("mcontroller.controlFly", "v"),
    ("mcontroller.controlForce", "v"),
    ("mcontroller.controlJump", "b"),
    ("mcontroller.controlModifiers", "m"),
    ("mcontroller.controlMove", "f? b?"),
    ("mcontroller.controlParameters", "m"),
    ("mcontroller.controlPathMove", "v b?"),
    ("mcontroller.controlRotation", "f"),
    ("mcontroller.force", "v"),
    ("mcontroller.rotate", "f"),
    ("mcontroller.setAnchorState", "i i"),
    ("mcontroller.setAutoClearControls", "b"),
    ("mcontroller.setPosition", "v"),
    ("mcontroller.setRotation", "f"),
    ("mcontroller.setVelocity", "v"),
    ("mcontroller.setXPosition", "f"),
    ("mcontroller.setXVelocity", "f"),
    ("mcontroller.setYPosition", "f"),
    ("mcontroller.setYVelocity", "f"),
    ("mcontroller.translate", "v"),
    ("monster.flyTo", "v"),
    ("monster.say", "s N?"),
    ("monster.sayPortrait", "s s N?"),
    ("monster.setActiveSkillName", "s?"),
    ("monster.setAggressive", "b"),
    ("monster.setAnimationParameter", "s"),
    ("monster.setDamageBar", "s"),
    ("monster.setDamageOnTouch", "b"),
    ("monster.setDamageParts", "S"),
    ("monster.setDamageSources", "l?"),
    ("monster.setDeathParticleBurst", "s?"),
    ("monster.setDeathSound", "s?"),
    ("monster.setDisplayNametag", "b"),
    ("monster.setInteractive", "b"),
    ("monster.setName", "s"),
    ("monster.setPhysicsForces", "l"),
    ("monster.setUniqueId", "s?"),
    ("monster.toAbsolutePosition", "v"),
    ("npc.dance", "s?"),
    ("npc.disableWornArmor", "b"),
    ("npc.emote", "s"),
    ("npc.getItemSlot", "s"),
    ("npc.say", "s N?"),
    ("npc.sayPortrait", "s s N?"),
    ("npc.setAggressive", "b"),
    ("npc.setAimPosition", "v"),
    ("npc.setDamageOnTouch", "b"),
    ("npc.setDeathParticleBurst", "s?"),
    ("npc.setDisplayNametag", "b"),
    ("npc.setDropPools", "S"),
    ("npc.setInteractive", "b"),
    ("npc.setItemSlot", "s"),
    ("npc.setKeepAlive", "b"),
    ("npc.setLounging", "i i?"),
    ("npc.setOfferedQuests", "l?"),
    ("npc.setPersistent", "b"),
    ("npc.setShifting", "b"),
    ("npc.setStatusText", "s?"),
    ("npc.setTurnInQuests", "S?"),
    ("npc.setUniqueId", "s?"),
    ("npc.toAbsolutePosition", "v"),
    ("object.getInputNodeIds", "i"),
    ("object.getInputNodeLevel", "i"),
    ("object.getInputNodePosition", "i"),
    ("object.getOutputNodeIds", "i"),
    ("object.getOutputNodeLevel", "i"),
    ("object.getOutputNodePosition", "i"),
    ("object.isInputNodeConnected", "i"),
    ("object.isOutputNodeConnected", "i"),
    ("object.isTouching", "i"),
    ("object.say", "s N?"),
    ("object.sayPortrait", "s s N?"),
    ("object.setAllOutputNodes", "b"),
    ("object.setAnimationParameter", "s"),
    ("object.setConfigParameter", "s"),
    ("object.setDamageSources", "l?"),
    ("object.setHealth", "f"),
    ("object.setInteractive", "b"),
    ("object.setMaterialSpaces", "l?"),
    ("object.setOfferedQuests", "l?"),
    ("object.setOutputNodeLevel", "i b"),
    ("object.setProcessingDirectives", "s"),
    ("object.setSoundEffectEnabled", "b"),
    ("object.setTurnInQuests", "S?"),
    ("object.setUniqueId", "s?"),
    ("object.smash", "b?"),
    ("object.toAbsolutePosition", "v"),
    ("physics.setCollisionEnabled", "s b"),
    ("physics.setCollisionPosition", "s v"),
    ("physics.setForceEnabled", "s b"),
    ("projectile.getParameter", "s"),
    ("projectile.setPower", "f"),
    ("projectile.setReferenceVelocity", "v?"),
    ("projectile.setTimeToLive", "f"),
    ("stagehand.setPosition", "v"),
    ("stagehand.setUniqueId", "s?"),
    ("status.addEphemeralEffect", "s f? i?"),
    ("status.addEphemeralEffects", "l i?"),
    ("status.addPersistentEffect", "s"),
    ("status.addPersistentEffects", "s l"),
    ("status.clearPersistentEffects", "s"),
    ("status.consumeResource", "s f"),
    ("status.damageTakenSince", "i?"),
    ("status.getPersistentEffects", "s"),
    ("status.giveResource", "s f"),
    ("status.inflictedDamageSince", "i?"),
    ("status.inflictedHitsSince", "i?"),
    ("status.isResource", "s"),
    ("status.modifyResource", "s f"),
    ("status.modifyResourcePercentage", "s f"),
    ("status.overConsumeResource", "s f"),
    ("status.removeEphemeralEffect", "s"),
    ("status.resetResource", "s"),
    ("status.resource", "s"),
    ("status.resourceLocked", "s"),
    ("status.resourceMax", "s"),
    ("status.resourcePercentage", "s"),
    ("status.resourcePositive", "s"),
    ("status.setPersistentEffects", "s l"),
    ("status.setPrimaryDirectives", "s?"),
    ("status.setResource", "s f"),
    ("status.setResourceLocked", "s b"),
    ("status.setResourcePercentage", "s f"),
    ("status.setStatusProperty", "s"),
    ("status.stat", "s"),
    ("status.statPositive", "s"),
    ("status.statusProperty", "s"),
    ("status.uniqueStatusEffectActive", "s"),
    ("vehicle.aimPosition", "s"),
    ("vehicle.controlHeld", "s s"),
    ("vehicle.entityLoungingIn", "s"),
    ("vehicle.setAnimationParameter", "s"),
    ("vehicle.setDamageSourceEnabled", "s b"),
    ("vehicle.setForceRegionEnabled", "s b"),
    ("vehicle.setInteractive", "b"),
    ("vehicle.setLoungeDance", "s s?"),
    ("vehicle.setLoungeDirectives", "s s?"),
    ("vehicle.setLoungeEmote", "s s?"),
    ("vehicle.setLoungeEnabled", "s b"),
    ("vehicle.setLoungeOrientation", "s s"),
    ("vehicle.setLoungeStatusEffects", "s l"),
    ("vehicle.setMovingCollisionEnabled", "s b"),
    ("vehicle.setPersistent", "b"),
    ("world.addBiomeRegion", "v s s i"),
    ("world.biomeBlocksAt", "v"),
    ("world.breakObject", "i b"),
    ("world.breathable", "v"),
    ("world.callScriptedEntity", "i s"),
    ("world.collisionBlocksAlongLine", "v v t? i?"),
    ("world.containerAddItems", "i"),
    ("world.containerAvailable", "i"),
    ("world.containerClose", "i"),
    ("world.containerConsume", "i"),
    ("world.containerConsumeAt", "i i i"),
    ("world.containerItemApply", "i x i"),
    ("world.containerItemAt", "i i"),
    ("world.containerItems", "i"),
    ("world.containerItemsCanFit", "i"),
    ("world.containerItemsFitWhere", "i"),
    ("world.containerOpen", "i"),
    ("world.containerPutItemsAt", "i x i"),
    ("world.containerSize", "i"),
    ("world.containerStackItems", "i"),
    ("world.containerSwapItems", "i x i"),
    ("world.containerSwapItemsNoCombine", "i x i"),
    ("world.containerTakeAll", "i"),
    ("world.containerTakeAt", "i i"),
    ("world.containerTakeNumItemsAt", "i i i"),
    ("world.damageTileArea", "v f s v s f i? i?"),
    ("world.damageTiles", "p s v s f i? i?"),
    ("world.debugLine", "v v"),
    ("world.debugPoint", "v"),
    ("world.debugPoly", "p"),
    ("world.destroyLiquid", "v"),
    ("world.distance", "v v"),
    ("world.dungeonId", "v"),
    ("world.enqueuePlacement", "t i?"),
    ("world.entityAggressive", "i"),
    ("world.entityCanDamage", "i i"),
    ("world.entityCurrency", "i s"),
    ("world.entityDamageTeam", "i"),
    ("world.entityDescription", "i s?"),
    ("world.entityExists", "i"),
    ("world.entityGender", "i"),
    ("world.entityHandItem", "i s"),
    ("world.entityHandItemDescriptor", "i s"),
    ("world.entityHasCountOfItem", "i x b?"),
    ("world.entityHealth", "i"),
    ("world.entityLineQuery", "v v t?"),
    ("world.entityMetaBoundBox", "i"),
    ("world.entityMouthPosition", "i"),
    ("world.entityName", "i"),
    ("world.entityPortrait", "i s"),
    ("world.entityPosition", "i"),
    ("world.entityQuery", "v x t?"),
    ("world.entitySpecies", "i"),
    ("world.entityType", "i"),
    ("world.entityTypeName", "i"),
    ("world.entityUniqueId", "i"),
    ("world.entityVelocity", "i"),
    ("world.environmentStatusEffects", "v"),
    ("world.expandBiomeRegion", "v i"),
    ("world.farmableStage", "i"),
    ("world.findPlatformerPath", "v v m"),
    ("world.findUniqueEntity", "s"),
    ("world.forceDestroyLiquid", "v"),
    ("world.getNpcScriptParameter", "i s"),
    ("world.getObjectParameter", "i s"),
    ("world.getProperty", "s"),
    ("world.gravity", "v"),
    ("world.inSurfaceLayer", "v"),
    ("world.isEntityInteractive", "i"),
    ("world.isMonster", "i b?"),
    ("world.isNpc", "i i?"),
    ("world.isPlayerModified", "r"),
    ("world.isTileProtected", "v"),
    ("world.isVisibleToPlayer", "r"),
    ("world.itemDropItem", "i"),
    ("world.itemDropQuery", "v x t?"),
    ("world.lightLevel", "v"),
    ("world.lineCollision", "v v t?"),
    ("world.lineTileCollision", "v v t?"),
    ("world.lineTileCollisionPoint", "v v t?"),
    ("world.liquidAlongLine", "v v"),
    ("world.loadRegion", "r"),
    ("world.loadUniqueEntity", "s"),
    ("world.loungeableOccupied", "i"),
    ("world.loungeableQuery", "v x t?"),
    ("world.magnitude", "v v?"),
    ("world.material", "v s"),
    ("world.materialColor", "v s"),
    ("world.materialHueShift", "v s"),
    ("world.mod", "v s"),
    ("world.modHueShift", "v s"),
    ("world.monsterQuery", "v x t?"),
    ("world.monsterType", "i"),
    ("world.npcLineQuery", "v v t?"),
    ("world.npcQuery", "v x t?"),
    ("world.npcType", "i"),
    ("world.objectAt", "v"),
    ("world.objectLineQuery", "v v t?"),
    ("world.objectQuery", "v x t?"),
    ("world.objectSpaces", "i"),
    ("world.oceanLevel", "v"),
    ("world.placeDungeon", "s v i?"),
    ("world.placeMaterial", "v s s i? b"),
    ("world.placeMod", "v s s i? b"),
    ("world.placeObject", "s v i?"),
    ("world.platformerPathStart", "v v m"),
    ("world.playerQuery", "v x t?"),
    ("world.pointCollision", "v t?"),
    ("world.pointTileCollision", "v t?"),
    ("world.polyCollision", "p v? t?"),
    ("world.polyContains", "p v"),
    ("world.pregenerateAddBiome", "v i"),
    ("world.pregenerateExpandBiome", "v i"),
    ("world.radialTileQuery", "v f s"),
    ("world.rectCollision", "r t?"),
    ("world.rectTileCollision", "r t?"),
    ("world.regionActive", "r"),
    ("world.resolvePolyCollision", "p v f t?"),
    ("world.sendEntityMessage", "x s"),
    ("world.setDungeonBreathable", "i b?"),
    ("world.setDungeonGravity", "i f?"),
    ("world.setDungeonId", "r i"),
    ("world.setLayerEnvironmentBiome", "v"),
    ("world.setMaterialColor", "v s i"),
    ("world.setPlanetType", "s s"),
    ("world.setPlayerStart", "v b?"),
    ("world.setProperty", "s"),
    ("world.setSkyTime", "f"),
    ("world.setTileProtection", "i b"),
    ("world.setUniqueId", "i s"),
    ("world.setUniverseFlag", "s"),
    ("world.spawnItem", "x v i? x v? f?"),
    ("world.spawnLiquid", "v i f"),
    ("world.spawnMonster", "s v o?"),
    ("world.spawnNpc", "v s s f i?"),
    ("world.spawnProjectile", "s v i? v? b"),
    ("world.spawnStagehand", "v s"),
    ("world.spawnTreasure", "v s f i?"),
    ("world.spawnVehicle", "s v"),
    ("world.stagehandType", "i"),
    ("world.takeItemDrop", "i i?"),
    ("world.tileIsOccupied", "v b? b?"),
    ("world.tryPlaceDungeon", "s v i?"),
    ("world.underground", "v"),
    ("world.universeFlagSet", "s"),
    ("world.windLevel", "v"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(name: &str, args: JsonValue) -> Option<JsonValue> {
        match convert(name, args.as_array().unwrap()).ok()? {
            Call::Run(args) => Some(JsonValue::Array(args.into_owned())),
            Call::Answer(answer) => Some(json!({"answer": answer})),
        }
    }

    #[test]
    fn arguments_convert_as_in_vanilla() {
        assert_eq!(run("monster.setAggressive", json!([])), Some(json!([false])));
        assert_eq!(run("monster.setAggressive", json!([0])), Some(json!([true])));
        assert_eq!(run("monster.setName", json!([5])), Some(json!(["5"])));
        assert_eq!(run("monster.setName", json!([])), None);
        assert_eq!(run("npc.setStatusText", json!([])), Some(json!([])));
        assert_eq!(run("npc.setStatusText", json!([true])), None);
        assert_eq!(run("npc.setDropPools", json!([["a", 1]])), Some(json!([["a", "1"]])));
        assert_eq!(run("npc.setDropPools", json!([["a", null]])), Some(json!([["a"]])));
        assert_eq!(run("npc.say", json!(["x", {"a": null, "b": 1}])), Some(json!(["x", {"b": "1"}])));
        assert_eq!(run("world.regionActive", json!([])), Some(json!({"answer": true})));
        assert_eq!(run("world.polyContains", json!([{}, [1, "2", 3]])), Some(json!([[], [1, 2.0]])));
        assert_eq!(run("mcontroller.controlParameters", json!([[1]])), Some(json!([{}])));
        assert_eq!(run("unknown.callback", json!([1])), Some(json!([1])));
    }
}
