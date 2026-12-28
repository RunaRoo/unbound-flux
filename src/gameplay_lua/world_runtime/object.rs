//! Object Lua (`Object` master script component).
//!
//! An Object script runs in the shared entity lane like monster/NPC scripts.
//! Its execution frame is an `ExecutionFrame` whose actor parts are inert
//! (objects have no movement or status controller) plus `ObjectFrameState`,
//! the master-owned Object state that `object.*` / `animator.*` mutate. The
//! World owner moves that state in before each script call and takes it back
//! afterwards to publish NetElement deltas.

use super::*;
use crate::entity::animator::Animator;

/// Master-side Object state a script can read or change.
#[derive(Debug, Clone)]
pub struct ObjectFrameState {
    pub name: String,
    /// -1 left, 1 right (`numericalDirection`).
    pub direction: i8,
    pub tile_position: [i32; 2],
    /// Orientation spaces relative to `tile_position`.
    pub spaces: Vec<[i32; 2]>,
    /// `Object::metaBoundBox` relative to the position.
    pub meta_bound_box: [f32; 4],
    pub interactive: bool,
    /// Color::toRgbaF channels, as stored in `ObjectState`.
    pub light_color: [f32; 4],
    pub sound_effect_enabled: bool,
    /// `m_parameters`: instance parameters (setConfigParameter).
    pub parameters: JsonMap<String, JsonValue>,
    pub parameters_changed: bool,
    /// Set by `object.setMaterialSpaces`; applied by the World owner.
    pub material_spaces: Option<Vec<([i32; 2], u16)>>,
    pub input_nodes: Vec<ObjectWireNode>,
    pub output_nodes: Vec<ObjectWireNode>,
    pub chat_counter: u64,
    pub chat_message: String,
    pub chat_portrait: String,
    pub chat_config: JsonValue,
    pub scripted_animation_parameters: BTreeMap<String, JsonValue>,
    pub animator: Option<Animator>,
    /// `m_animationCenterLine`: what a left-facing Object is mirrored about.
    pub animation_center_line: f32,
    pub health: f32,
    /// `object.smash(bool)` request, executed by the World owner.
    pub smash: Option<bool>,
    /// `m_damageSources` (object.setDamageSources).
    pub damage_sources: Vec<crate::combat::DamageSource>,
    /// Script-set `offeredQuests` (encoded) / `turnInQuests`; None keeps
    /// the EntityCreate values.
    pub offered_quests: Option<Vec<u8>>,
    pub turn_in_quests: Option<Vec<String>>,
    /// `PhysicsObject` forces / moving collisions (objectType "physics").
    pub physics: Option<crate::item::object::PhysicsObjectNet>,
}

impl ObjectFrameState {
    /// Object::update mirrors the animator by the Object's direction, whatever
    /// a script asked for before.
    pub fn reset_flip(&mut self) {
        let (left, center_line) = (self.direction < 0, self.animation_center_line);
        if let Some(animator) = self.animator.as_mut() { animator.set_flipped_about(left, center_line); }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ObjectWireNode {
    pub position: [i32; 2],
    pub level: bool,
    pub connections: Vec<crate::world::wiring::WireConnection>,
    /// (entity id, node index) of the Objects at the other ends, resolved by
    /// the World owner before each script call (`getInputNodeIds`).
    pub connected_entities: Vec<(i32, u64)>,
}

/// Actor fields an Object frame never uses. `mcontroller` / `status` are not
/// installed for Object scripts, so these are never observed by Lua.
pub(super) fn inert_movement() -> ActorMovementProfile {
    ActorMovementProfile {
        parameters: Arc::new(JsonValue::Object(JsonMap::new())),
        polygon: Arc::from(Vec::new()),
        actor: Default::default(),
        movement_defaults: Default::default(),
        movement: crate::entity::movement::MovementParameters {
            mass: 1.0,
            gravity_multiplier: 0.0,
            bounce_factor: 0.0,
            stop_on_first_bounce: false,
            max_movement_per_step: 0.0,
            speed_limit: None,
            liquid_buoyancy: 0.0,
            air_buoyancy: 0.0,
            air_friction: 0.0,
            liquid_friction: 0.0,
            ground_friction: 0.0,
            collision_enabled: false,
            friction_enabled: false,
            gravity_enabled: false,
            ignore_platform_collision: true,
            rest_duration: 0,
        },
        collision_bounds: [0.0; 4],
        walk_speed: 0.0,
        run_speed: 0.0,
        fly_speed: 0.0,
        minimum_liquid_percentage: 0.0,
        liquid_impedance: 0.0,
        normal_ground_friction: 0.0,
        ambulating_ground_friction: 0.0,
        ground_force: 0.0,
        air_force: 0.0,
        liquid_force: 0.0,
        jump_speed: 0.0,
        fall_status_speed_min: 0.0,
    }
}

impl ExecutionFrame {
    pub(super) fn for_object(
        entity_id: i32,
        unique_id: Option<String>,
        config: Arc<JsonValue>,
        world: Arc<GameplayWorldSnapshot>,
        object: ObjectFrameState,
    ) -> Self {
        let position = Vec2::new(object.tile_position[0] as f32, object.tile_position[1] as f32);
        Self {
            admin_protected: false,
            stagehand_dead: false,
            creature: None,
            entity_id,
            entity_type: "object".to_owned(),
            archetype: object.name.clone(),
            seed: 0,
            transform: EntityTransform { position, velocity: Vec2::new(0.0, 0.0), facing: object.direction },
            movement: inert_movement(),
            movement_runtime: MovementRuntimeState::default(),
            status: StatusControllerState::default(),
            // Objects are always persistent TileEntities.
            persistent: true,
            keep_alive: false,
            unique_id,
            last_liquid_percentage: 0.0,
            parameters: Arc::new(JsonValue::Object(object.parameters.clone())),
            config,
            world,
            object: Some(Box::new(object)),
            projectile: None,
            vehicle: None,
        }
    }
}

fn object_frame(host: &mut HostState, id: u64) -> Result<&mut ObjectFrameState> {
    host.frame_mut(id)?
        .object
        .as_deref_mut()
        .context("object callback outside an Object execution frame")
}

fn node<'a>(nodes: &'a [ObjectWireNode], args: &[JsonValue]) -> Result<&'a ObjectWireNode> {
    let index = u32_arg(args, 0)? as usize;
    // Vanilla List::at throws for an out-of-range node.
    nodes.get(index).with_context(|| format!("wire node index {index} out of range"))
}

/// LuaConverter<Color>: a color name, "#hex" or a list of three or four
/// integers (cut to a byte).
pub(super) fn color_arg(value: Option<&JsonValue>) -> Result<[f32; 4]> {
    let bytes = match value {
        Some(JsonValue::Array(list)) => {
            let channel = |index: usize| list.get(index).and_then(super::json_integer).map(|value| value as u8);
            match (channel(0), channel(1), channel(2)) {
                (Some(r), Some(g), Some(b)) => [r, g, b, channel(3).unwrap_or(255)],
                _ => bail!("a color needs three integer channels"),
            }
        }
        Some(name @ JsonValue::String(_)) => crate::item::object::parse_vanilla_color(name)?,
        _ => bail!("color must be a name or a list of channels"),
    };
    Ok(bytes.map(|channel| f32::from(channel) / 255.0))
}

/// LuaConverter<Color>: the alpha channel only when it is not opaque.
fn color_json(color: [f32; 4]) -> JsonValue {
    let bytes = color.map(|channel| (channel * 255.0).round() as u8);
    if bytes[3] == 255 { json!(bytes[..3]) } else { json!(bytes) }
}

fn replace_tags(line: &str, tags: Option<&JsonValue>) -> String {
    let Some(tags) = tags.and_then(JsonValue::as_object) else { return line.to_owned(); };
    let mut result = line.to_owned();
    for (key, value) in tags {
        let value = value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string());
        result = result.replace(&format!("<{key}>"), &value);
    }
    result
}

/// `PhysicsObject::init` `physics` callbacks. Unknown names throw like
/// Vanilla `Map::get`.
pub(super) fn dispatch_physics(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let object = object_frame(host, id)?;
    let physics = object.physics.as_mut().context("physics callbacks exist only on PhysicsObjects")?;
    let key = &*string_arg(args, 0)?;
    match name {
        "setForceEnabled" => {
            *physics.forces.get_mut(key).with_context(|| format!("no physicsForces entry '{key}'"))? = bool_arg(args, 1)?;
        }
        "setCollisionPosition" => {
            let p = args.get(1).and_then(JsonValue::as_array).context("setCollisionPosition expects a vector")?;
            let n = |i: usize| p.get(i).and_then(JsonValue::as_f64).map(|v| v as f32).context("vector component");
            let position = [n(0)?, n(1)?];
            if !position[0].is_finite() || !position[1].is_finite() { bail!("collision position must be finite"); }
            physics.collisions.get_mut(key).with_context(|| format!("no physicsCollisions entry '{key}'"))?.0 = position;
        }
        "setCollisionEnabled" => {
            physics.collisions.get_mut(key).with_context(|| format!("no physicsCollisions entry '{key}'"))?.1 = bool_arg(args, 1)?;
        }
        other => bail!("unknown physics callback '{other}'"),
    }
    Ok(JsonValue::Null)
}

/// `Object::makeObjectCallbacks`.
pub(super) fn dispatch_object(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let threat_level = host.frame(id)?.world.threat_level;
    let level_config = json_query(host.frame(id)?.config.as_ref(), "level")?.cloned();
    let material_ids = host.root.clone();
    let world_entities = host.frame(id)?.world.clone();
    let object = object_frame(host, id)?;
    let base = object_position(object);
    let position = move || base;
    match name {
        "name" => Ok(json!(object.name)),
        "direction" => Ok(json!(object.direction)),
        "position" => Ok(json!(position())),
        "toAbsolutePosition" => {
            let p = args.first().and_then(JsonValue::as_array).context("toAbsolutePosition expects a vector")?;
            let x = p.first().and_then(JsonValue::as_f64).context("vector x")? as f32;
            let y = p.get(1).and_then(JsonValue::as_f64).context("vector y")? as f32;
            let base = position();
            Ok(json!([x + base[0], y + base[1]]))
        }
        "setInteractive" => {
            object.interactive = bool_arg(args, 0)?;
            Ok(JsonValue::Null)
        }
        "boundBox" => {
            let base = position();
            let b = object.meta_bound_box;
            Ok(json!([b[0] + base[0], b[1] + base[1], b[2] + base[0], b[3] + base[1]]))
        }
        "spaces" => Ok(json!(object.spaces)),
        "setProcessingDirectives" => {
            let directives = string_arg(args, 0)?.into_owned();
            if let Some(animator) = object.animator.as_mut() { animator.set_directives(&directives); }
            Ok(JsonValue::Null)
        }
        // Object::setDamageSources: nil clears.
        "setDamageSources" => {
            object.damage_sources = match args.first() {
                None | Some(JsonValue::Null) => Vec::new(),
                Some(JsonValue::Object(entries)) if entries.is_empty() => Vec::new(),
                Some(JsonValue::Array(list)) => list.iter().map(crate::combat::DamageSource::from_json).collect::<Result<_>>()?,
                Some(_) => bail!("object.setDamageSources requires a list of damage sources"),
            };
            Ok(JsonValue::Null)
        }
        "setSoundEffectEnabled" => {
            object.sound_effect_enabled = bool_arg(args, 0)?;
            Ok(JsonValue::Null)
        }
        "smash" => {
            object.smash = Some(bool_arg_default(args, 0, false)?);
            Ok(JsonValue::Null)
        }
        "level" => Ok(level_config.unwrap_or_else(|| json!(threat_level))),
        "say" | "sayPortrait" => {
            let (line, portrait, tags, config) = if name == "say" {
                (&*string_arg(args, 0)?, String::new(), args.get(1), args.get(2))
            } else {
                (&*string_arg(args, 0)?, string_arg(args, 1)?.into_owned(), args.get(2), args.get(3))
            };
            let line = replace_tags(line, tags);
            if line.is_empty() { return Ok(json!(false)); }
            object.chat_counter = object.chat_counter.wrapping_add(1);
            object.chat_message = line;
            object.chat_portrait = portrait;
            object.chat_config = config.cloned().unwrap_or(JsonValue::Null);
            Ok(json!(true))
        }
        "isTouching" => {
            let target = i32_arg(args, 0)?;
            // Entity::collisionArea: only creatures and drops have one.
            let Some(entity) = world_entities.entity(target)
                .filter(|entity| matches!(entity.entity_type, "player" | "monster" | "npc" | "vehicle" | "itemDrop")) else { return Ok(json!(false)); };
            let (Some(entity_position), Some(bounds)) = (entity.position, entity.collision_bounds) else {
                return Ok(json!(false));
            };
            let base = position();
            let (min_x, min_y, max_x, max_y) = object.spaces.iter().fold(
                (f32::MAX, f32::MAX, f32::MIN, f32::MIN),
                |(a, b, c, d), s| (a.min(s[0] as f32), b.min(s[1] as f32), c.max(s[0] as f32 + 1.0), d.max(s[1] as f32 + 1.0)),
            );
            if min_x > max_x { return Ok(json!(false)); }
            let geometry = world_entities.geometry;
            let dx = geometry.diff_f32(entity_position.x, base[0]);
            let overlap_x = (dx + bounds[0]).max(min_x) < (dx + bounds[2]).min(max_x);
            let overlap_y = (entity_position.y - base[1] + bounds[1]).max(min_y) < (entity_position.y - base[1] + bounds[3]).min(max_y);
            Ok(json!(overlap_x && overlap_y))
        }
        "setLightColor" => {
            object.light_color = color_arg(args.first())?;
            Ok(JsonValue::Null)
        }
        "getLightColor" => Ok(color_json(object.light_color)),
        "inputNodeCount" => Ok(json!(object.input_nodes.len())),
        "outputNodeCount" => Ok(json!(object.output_nodes.len())),
        "getInputNodePosition" => Ok(json!(node(&object.input_nodes, args)?.position)),
        "getOutputNodePosition" => Ok(json!(node(&object.output_nodes, args)?.position)),
        "getInputNodeLevel" => Ok(json!(node(&object.input_nodes, args)?.level)),
        "getOutputNodeLevel" => Ok(json!(node(&object.output_nodes, args)?.level)),
        "isInputNodeConnected" => Ok(json!(!node(&object.input_nodes, args)?.connections.is_empty())),
        "isOutputNodeConnected" => Ok(json!(!node(&object.output_nodes, args)?.connections.is_empty())),
        // [[entityId, nodeIndex], ...]; the prelude turns it into Vanilla's
        // {[entityId] = nodeIndex} table with integer keys.
        "getInputNodeIds" | "getOutputNodeIds" => {
            let nodes = if name == "getInputNodeIds" { &object.input_nodes } else { &object.output_nodes };
            let pairs = node(nodes, args)?.connected_entities.iter()
                .map(|(entity, index)| json!([entity, index]))
                .collect::<Vec<_>>();
            Ok(JsonValue::Array(pairs))
        }
        "setOutputNodeLevel" => {
            let index = u32_arg(args, 0)? as usize;
            let level = bool_arg(args, 1)?;
            object.output_nodes.get_mut(index)
                .with_context(|| format!("wire node index {index} out of range"))?
                .level = level;
            Ok(JsonValue::Null)
        }
        "setAllOutputNodes" => {
            let level = bool_arg(args, 0)?;
            for node in &mut object.output_nodes { node.level = level; }
            Ok(JsonValue::Null)
        }
        "setConfigParameter" => {
            let key = string_arg(args, 0)?.into_owned();
            let value = args.get(1).cloned().unwrap_or(JsonValue::Null);
            object.parameters.insert(key.clone(), value.clone());
            object.parameters_changed = true;
            let frame = host.frame_mut(id)?;
            if let Some(config) = Arc::make_mut(&mut frame.config).as_object_mut() {
                config.insert(key, value);
            }
            Ok(JsonValue::Null)
        }
        "setAnimationParameter" => {
            let key = string_arg(args, 0)?.into_owned();
            object.scripted_animation_parameters.insert(key, args.get(1).cloned().unwrap_or(JsonValue::Null));
            Ok(JsonValue::Null)
        }
        "setMaterialSpaces" => {
            let root = material_ids.context("object.setMaterialSpaces requires RustRoot")?;
            let mut spaces = Vec::new();
            for space in args.first().and_then(JsonValue::as_array).map(Vec::as_slice).unwrap_or_default() {
                let pair = space.as_array().context("material space must be [position, material]")?;
                let position = pair.first().and_then(JsonValue::as_array).context("material space position")?;
                let x = json_integer(position.first().unwrap_or(&JsonValue::Null)).context("material space x")?;
                let y = json_integer(position.get(1).unwrap_or(&JsonValue::Null)).context("material space y")?;
                let material = pair.get(1).and_then(JsonValue::as_str).context("material space material name")?;
                let material = root.material_id(material)
                    .with_context(|| format!("unknown material '{material}'"))?;
                spaces.push(([i32::try_from(x)?, i32::try_from(y)?], material));
            }
            object.material_spaces = Some(spaces);
            Ok(JsonValue::Null)
        }
        "health" => Ok(json!(object.health)),
        "setHealth" => {
            let health = args.first().and_then(JsonValue::as_f64).context("setHealth expects a number")? as f32;
            if !health.is_finite() { bail!("Object health must be finite"); }
            object.health = health;
            Ok(JsonValue::Null)
        }
        "uniqueId" => Ok(host.frame(id)?.unique_id.clone().map(JsonValue::String).unwrap_or(JsonValue::Null)),
        "setUniqueId" => {
            host.frame_mut(id)?.unique_id = args.first().and_then(JsonValue::as_str).map(str::to_owned);
            Ok(JsonValue::Null)
        }
        // Not replicated by Flux yet; accepted so scripts keep running.
        // Object::setOfferedQuests / setTurnInQuests.
        "setOfferedQuests" => {
            object.offered_quests = Some(crate::entity::quest_wire::encode_offered_quests(args.first())?);
            Ok(JsonValue::Null)
        }
        "setTurnInQuests" => {
            let mut list: Vec<String> = args.first().and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default();
            list.sort();
            list.dedup();
            object.turn_in_quests = Some(list);
            Ok(JsonValue::Null)
        }
        _ => bail!("unsupported object callback {name}"),
    }
}

fn object_position(object: &ObjectFrameState) -> [f32; 2] {
    [object.tile_position[0] as f32, object.tile_position[1] as f32]
}

/// `animator.*` for an Object context.
pub(super) fn dispatch_object_animator(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let object = object_frame(host, id)?;
    match object.animator.as_mut() {
        Some(animator) => animator.callback(name, args),
        // Vanilla gives every Object a NetworkedAnimator; without an
        // `animation` config it has no parts, states or sounds.
        None => match name {
            "hasSound" | "hasTransformationGroup" | "hasRotationGroup" => Ok(json!(false)),
            _ => bail!("Object '{}' has no animation config for animator.{name}", object.name),
        },
    }
}

/// Result of one Object script call.
pub struct ObjectScriptOutcome {
    pub object: ObjectFrameState,
    pub unique_id: Option<String>,
    /// The script raised; Vanilla `setError` stops the script component
    /// but the Object itself stays.
    pub failed: bool,
    pub value: Option<JsonValue>,
}

/// Everything needed to (re)create an Object script context.
#[derive(Debug, Clone)]
pub struct ObjectScriptSpec {
    pub scripts: Arc<[String]>,
    pub update_delta: u32,
    pub config: Arc<JsonValue>,
    pub storage: JsonValue,
}

impl WorldGameplayLuaRuntime {
    /// Whether the Object's script context exists (its `init` ran).
    pub fn object_initialized(&self, entity_id: i32) -> bool {
        self.contexts.contains_key(&ContextKey::Object(entity_id))
    }

    /// Whether `tick_object` has anything to run this step: `init`, or an
    /// `update` whose script delta has passed.
    pub fn object_due(&self, entity_id: i32, step: u64) -> Result<bool> {
        let Some(id) = self.contexts.get(&ContextKey::Object(entity_id)) else { return Ok(true); };
        let host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
        let context = host.context(*id)?;
        // A failed context reports its failure through `tick_object`.
        Ok(context.failed || context.due(step))
    }

    /// Run `init` (first call) and, when due and not `init_only`, `update`
    /// for one Object.
    #[allow(clippy::too_many_arguments)]
    pub fn tick_object(
        &mut self,
        entity_id: i32,
        unique_id: Option<String>,
        spec: &ObjectScriptSpec,
        object: ObjectFrameState,
        world: Arc<GameplayWorldSnapshot>,
        step: u64,
        tiles: Option<&mut dyn crate::gameplay_lua::GameplayTileView>,
        arena: Option<&mut ServerEntityMap>,
        init_only: bool,
    ) -> Result<ObjectScriptOutcome> {
        let _tiles = TileViewGuard::install(&self.host, tiles)?;
        let _arena = ArenaGuard::install(&self.host, arena)?;
        let key = ContextKey::Object(entity_id);
        let mut frame = Some(ExecutionFrame::for_object(entity_id, unique_id.clone(), spec.config.clone(), world, object));
        if !self.contexts.contains_key(&key) {
            // Init failure consumes the frame; keep what the caller needs.
            let backup = frame.as_ref().and_then(|frame| frame.object.clone());
            let created = self.ensure_context_with_storage(
                key.clone(),
                GameplayLuaLane::Entity,
                ScriptContextKind::Object,
                entity_id,
                spec.scripts.as_ref(),
                spec.config.clone(),
                spec.update_delta,
                None,
                frame.take(),
                spec.storage.clone(),
            );
            match created {
                Ok((_, returned)) => frame = returned,
                Err(error) => {
                    tracing::error!(world = %self.world_id, entity_id, %error, "Object script init failed");
                    crate::starbound_lua::gameplay::report::record_gameplay_error(
                        &format!("{}:init:object", self.world_id),
                        spec.scripts.first().map(String::as_str).unwrap_or("<unknown>"),
                        &error.to_string(),
                    );
                    return Ok(ObjectScriptOutcome {
                        object: *backup.context("Object frame state lost during failed init")?,
                        unique_id,
                        failed: true,
                        value: None,
                    });
                }
            }
        }
        let mut frame = frame.context("Object execution frame lost during script init")?;
        let context_id = *self.contexts.get(&key).context("Object context disappeared")?;
        let (due, script_dt, failed) = {
            let host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            let context = host.context(context_id)?;
            (context.due(step) && !init_only, context.update_delta as f32 * WORLD_TIMESTEP, context.failed)
        };
        let mut script_failed = failed;
        if due && !failed {
            {
                let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
                host.current_context = Some(context_id);
                host.current = Some(frame);
            }
            let update = self.entity_lane_mut().update_context(context_id, script_dt);
            let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            host.unwind_nested();
            frame = host.current.take().context("Object execution frame lost during update")?;
            host.current_context = None;
            host.take_entity_failure(entity_id);
            match update {
                Ok(()) => host.context_mut(context_id)?.last_update_step = Some(step),
                Err(error) => {
                    host.context_mut(context_id)?.failed = true;
                    script_failed = true;
                    drop(host);
                    tracing::error!(world = %self.world_id, entity_id, scripts = ?spec.scripts, %error, "Object script update failed; script stopped");
                    crate::starbound_lua::gameplay::report::record_gameplay_error(
                        &format!("{}:update:object", self.world_id),
                        spec.scripts.first().map(String::as_str).unwrap_or("<unknown>"),
                        &error.to_string(),
                    );
                }
            }
        }
        Ok(ObjectScriptOutcome {
            unique_id: frame.unique_id.clone(),
            object: *frame.object.take().context("Object frame state lost")?,
            failed: script_failed,
            value: None,
        })
    }

    /// Call a script function on an Object (`onInteraction`,
    /// `onInputNodeChange`, `die`, ...). `None` value when the context or the
    /// function does not exist; `Some(Null)` when it returned nil (Vanilla
    /// `invoke<Json>` gives a null Json, which `Object::interact` turns into
    /// "no action" instead of the config `interactAction`).
    #[allow(clippy::too_many_arguments)]
    pub fn call_object(
        &mut self,
        entity_id: i32,
        unique_id: Option<String>,
        config: Arc<JsonValue>,
        object: ObjectFrameState,
        world: Arc<GameplayWorldSnapshot>,
        function: &str,
        arguments: &JsonValue,
        tiles: Option<&mut dyn crate::gameplay_lua::GameplayTileView>,
        // The World's other entities, so the call can reach NPCs, Monsters
        // and Stagehands (findUniqueEntity, callScriptedEntity, messages)
        // exactly like the regular update does.
        arena: Option<&mut ServerEntityMap>,
    ) -> Result<ObjectScriptOutcome> {
        let Some(context_id) = self.contexts.get(&ContextKey::Object(entity_id)).copied() else {
            return Ok(ObjectScriptOutcome { object, unique_id, failed: false, value: None });
        };
        let _tiles = TileViewGuard::install(&self.host, tiles)?;
        let _arena = ArenaGuard::install(&self.host, arena)?;
        {
            let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            if host.context(context_id)?.failed {
                return Ok(ObjectScriptOutcome { object, unique_id, failed: true, value: None });
            }
            host.current_context = Some(context_id);
            host.current = Some(ExecutionFrame::for_object(entity_id, unique_id, config, world, object));
        }
        let result = self.entity_lane_mut().call_context_checked(context_id, function, arguments)
            .map(|value| value.map(|returned| returned.unwrap_or(JsonValue::Null)));
        let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
        host.unwind_nested();
        let mut frame = host.current.take().context("Object execution frame lost during call")?;
        host.current_context = None;
        host.take_entity_failure(entity_id);
        let (failed, value) = match result {
            Ok(value) => (false, value),
            Err(error) => {
                host.context_mut(context_id)?.failed = true;
                tracing::error!(world = %self.world_id, entity_id, function, %error, "Object script call failed; script stopped");
                (true, None)
            }
        };
        Ok(ObjectScriptOutcome {
            unique_id: frame.unique_id.clone(),
            object: *frame.object.take().context("Object frame state lost")?,
            failed,
            value,
        })
    }

    /// Deliver an entity message to an Object script (`Object::receiveMessage`).
    #[allow(clippy::too_many_arguments)]
    pub fn message_object(
        &mut self,
        entity_id: i32,
        unique_id: Option<String>,
        config: Arc<JsonValue>,
        object: ObjectFrameState,
        world: Arc<GameplayWorldSnapshot>,
        message: &str,
        arguments: &[JsonValue],
        is_local: bool,
        tiles: Option<&mut dyn crate::gameplay_lua::GameplayTileView>,
        arena: Option<&mut ServerEntityMap>,
    ) -> Result<(ObjectScriptOutcome, Option<JsonValue>)> {
        let Some(context_id) = self.contexts.get(&ContextKey::Object(entity_id)).copied() else {
            return Ok((ObjectScriptOutcome { object, unique_id, failed: false, value: None }, None));
        };
        let handled = self.host.lock()
            .map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?
            .contexts.get(&context_id)
            .is_some_and(|context| !context.failed && context.handlers.contains(message));
        if !handled {
            return Ok((ObjectScriptOutcome { object, unique_id, failed: false, value: None }, None));
        }
        let _tiles = TileViewGuard::install(&self.host, tiles)?;
        let _arena = ArenaGuard::install(&self.host, arena)?;
        {
            let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            host.current_context = Some(context_id);
            host.current = Some(ExecutionFrame::for_object(entity_id, unique_id, config, world, object));
        }
        let request = json!({
            "id": context_id,
            "message": message,
            "isLocal": is_local,
            "arguments": arguments,
            "n": arguments.len(),
        });
        let reply = self.entity_lane_mut().message_context(&request);
        let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
        host.unwind_nested();
        let mut frame = host.current.take().context("Object execution frame lost during message")?;
        host.current_context = None;
        host.take_entity_failure(entity_id);
        let (failed, value) = match reply {
            Ok(messaging::MessageReply::Handled(value)) => (false, Some(value)),
            Ok(messaging::MessageReply::NotHandled) => (false, None),
            Ok(messaging::MessageReply::Failed(error)) => {
                host.context_mut(context_id)?.failed = true;
                tracing::error!(world = %self.world_id, entity_id, entity_message = message, %error,
                    "Exception while invoking lua message handler");
                (true, None)
            }
            Err(error) => {
                tracing::error!(world = %self.world_id, entity_id, entity_message = message, %error,
                    "Object message delivery failed");
                (false, None)
            }
        };
        let outcome = ObjectScriptOutcome {
            unique_id: frame.unique_id.clone(),
            object: *frame.object.take().context("Object frame state lost")?,
            failed,
            value: None,
        };
        Ok((outcome, value))
    }

    /// `Object::uninit`: run `uninit` and return the script storage for disk.
    pub fn remove_object(
        &mut self,
        entity_id: i32,
        unique_id: Option<String>,
        config: Arc<JsonValue>,
        object: ObjectFrameState,
        world: Arc<GameplayWorldSnapshot>,
    ) -> Result<Option<JsonValue>> {
        let Some(context_id) = self.contexts.remove(&ContextKey::Object(entity_id)) else { return Ok(None); };
        {
            let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
            host.current_context = Some(context_id);
            host.current = Some(ExecutionFrame::for_object(entity_id, unique_id, config, world, object));
        }
        let destroyed = self.entity_lane_mut().destroy_context(context_id);
        let mut host = self.host.lock().map_err(|_| anyhow::anyhow!("gameplay Lua host lock poisoned"))?;
        host.unwind_nested();
        host.current.take();
        host.current_context = None;
        host.take_entity_failure(entity_id);
        host.remove_context(context_id);
        match destroyed {
            Ok(storage) => Ok(storage),
            Err(error) => {
                tracing::warn!(world = %self.world_id, entity_id, %error, "Object script uninit failed");
                Ok(None)
            }
        }
    }

    /// Current `storage` of a live Object script (for periodic disk writes).
    pub fn object_storage(&mut self, entity_id: i32) -> Option<JsonValue> {
        let context_id = self.contexts.get(&ContextKey::Object(entity_id)).copied()?;
        self.entity_lane_mut().context_storage(context_id).ok().flatten()
    }

    pub fn has_object_context(&self, entity_id: i32) -> bool {
        self.contexts.contains_key(&ContextKey::Object(entity_id))
    }
}
