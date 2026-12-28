//! Monster-family state and protocol-747 composition. MonsterVariant construction
//! mirrors Vanilla's deterministic part/skill resolver before wire admission.
use super::{
    ServerEntity, ServerEntityClass,
    animator::Animator,
    net_state::{self as net, NetState},
};
use crate::{
    assets::AssetReference,
    game::Vec2,
    gameplay_lua::EntityScriptSpec,
    root::RustRoot,
    starbound_lua::gameplay::types::ScriptContextKind,
    worldgen::random::{RandomSource, StaticPart},
};
use anyhow::{Context, Result, bail};
use serde_json::{Map as JsonMap, Value, json};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone)]
pub struct CreatureState {
    pub animator: Animator,
    pub polygon: Arc<[Vec2<f32>]>,
    pub reversed: bool,
    pub level: f32,
    pub team_type: u8,
    pub team: u16,
    pub damage_on_touch: bool,
    pub aggressive: bool,
    pub death_particle: String,
    pub death_sound: String,
    /// `m_physicsForces` (encoded `List<PhysicsForceRegion>`; empty = none).
    pub physics_forces: Vec<u8>,
    /// The same regions parsed, for server-side application (world space).
    pub physics_force_regions: Vec<super::physics::force_regions::ForceRegion>,
    pub name: Option<String>,
    /// The monster type's name, used while `name` is not set.
    pub type_label: Option<String>,
    pub display_nametag: bool,
    /// Monster::addChatMessage: (m_newChatMessageEvent counter, m_chatMessage, m_chatPortrait).
    pub chat: (u64, String, String),
    pub interactive: bool,
    pub damage_bar: u8,
    pub drop_pool: Value,
    pub active_skill_name: String,
    pub mouth_offset: Vec2<f32>,
    pub animation_parameters: BTreeMap<String, Value>,
    pub last_wire: Option<Arc<NetState>>,
    pub effect_animators: BTreeMap<String, (String, Animator)>,
    pub combat: CreatureCombat,
    /// NPC-only state (Vanilla `Npc` / `NpcVariant`); None for Monsters.
    pub npc: Option<Box<super::npc::NpcState>>,
}

/// Monster combat state (Vanilla `Monster` / `MonsterVariant` combat members).
#[derive(Debug, Clone, Default)]
pub struct CreatureCombat {
    /// `m_damageSources` (set by `monster.setDamageSources`).
    pub damage_sources: Vec<crate::combat::DamageSource>,
    /// `m_animationDamageParts` (set by `monster.setDamageParts`).
    pub animation_damage_parts: std::collections::BTreeSet<String>,
    /// `MonsterVariant::animationDamageParts` (part name -> config with
    /// `anchorPart`, `damageSource`, `checkLineCollision`, `bounces`).
    pub animation_damage_part_configs: Arc<BTreeMap<String, Value>>,
    /// `MonsterVariant::touchDamageConfig` (null when absent).
    pub touch_damage: Value,
    pub touch_damage_multiplier: f32,
    /// `powerLevelFunction` evaluated at the monster level.
    pub level_power_multiplier: f32,
    /// `MonsterVariant::selfDamagePoly` (relative to the position).
    pub self_damage_poly: crate::combat::geometry::Poly,
    /// `MonsterVariant::metaBoundBox`.
    pub meta_bound_box: [f32; 4],
    pub knocked_out: bool,
    pub knockout_timer: f32,
    /// `knockoutTime` / `knockoutEffect` / `knockoutAnimationStates`.
    pub knockout_time: f32,
    pub knockout_effect: String,
    pub knockout_animation_states: Vec<(String, String)>,
    /// `m_deathDamageSourceKinds`.
    pub death_damage_source_kinds: std::collections::BTreeSet<String>,
}

/// Vanilla `jsonMerge`: null overlay preserves the base, objects merge
/// recursively, and every other overlay replaces the base value.
pub fn merge(base: Value, overlay: Value) -> Value {
    if overlay.is_null() {
        return base;
    }
    match (base, overlay) {
        (Value::Object(mut b), Value::Object(o)) => {
            for (k, v) in o {
                let old = b.remove(&k).unwrap_or(Value::Null);
                b.insert(k, merge(old, v));
            }
            Value::Object(b)
        }
        (_, v) => v,
    }
}

fn number(v: &Value, key: &str, default: f32) -> Result<f32> {
    let n = v
        .get(key)
        .map(|v| v.as_f64().context("creature number"))
        .transpose()?
        .unwrap_or(default as f64) as f32;
    if !n.is_finite() {
        bail!("non-finite creature {key}");
    }
    Ok(n)
}

fn vec2(v: &Value) -> Result<Vec2<f32>> {
    let a = v.as_array().context("collision vertex")?;
    if a.len() != 2 {
        bail!("collision vertex must have 2 components");
    }
    let x = a[0].as_f64().context("vertex x")? as f32;
    let y = a[1].as_f64().context("vertex y")? as f32;
    if !x.is_finite() || !y.is_finite() {
        bail!("non-finite vertex");
    }
    Ok(Vec2::new(x, y))
}

fn same_json_type(left: &Value, right: &Value) -> bool {
    matches!(
        (left, right),
        (Value::Null, Value::Null)
            | (Value::Bool(_), Value::Bool(_))
            | (Value::Number(_), Value::Number(_))
            | (Value::String(_), Value::String(_))
            | (Value::Array(_), Value::Array(_))
            | (Value::Object(_), Value::Object(_))
    )
}

/// Literal `MonsterDatabase::mergePartParameters` semantics.
fn merge_part_parameters(description: &Value, parameter_sets: &[&Value]) -> Result<Value> {
    let descriptions = description
        .as_object()
        .context("partParameterDescription must be an object")?;
    let mut merged = JsonMap::new();

    for (name, descriptor) in descriptions {
        let descriptor = descriptor
            .as_array()
            .with_context(|| format!("partParameterDescription.{name} must be an array"))?;
        let default = descriptor
            .get(1)
            .with_context(|| format!("partParameterDescription.{name} lacks a default"))?;
        merged.insert(name.clone(), default.clone());
    }

    for parameters in parameter_sets {
        let parameters = parameters
            .as_object()
            .context("monster part parameters must be an object")?;
        for (name, incoming) in parameters {
            let descriptor = descriptions
                .get(name)
                .with_context(|| {
                    format!("monster part parameter '{name}' has no merge description")
                })?
                .as_array()
                .with_context(|| format!("partParameterDescription.{name} must be an array"))?;
            let method = descriptor
                .first()
                .and_then(Value::as_str)
                .with_context(|| format!("partParameterDescription.{name}[0] must be a string"))?;
            let current = merged.get(name).cloned().unwrap_or(Value::Null);

            let next = if method.eq_ignore_ascii_case("add") {
                Value::from(
                    current.as_f64().with_context(|| {
                        format!("part parameter '{name}' add base must be numeric")
                    })? + incoming.as_f64().with_context(|| {
                        format!("part parameter '{name}' add value must be numeric")
                    })?,
                )
            } else if method.eq_ignore_ascii_case("multiply") {
                Value::from(
                    current.as_f64().with_context(|| {
                        format!("part parameter '{name}' multiply base must be numeric")
                    })? * incoming.as_f64().with_context(|| {
                        format!("part parameter '{name}' multiply value must be numeric")
                    })?,
                )
            } else if method.eq_ignore_ascii_case("merge") {
                if incoming.is_null() {
                    current
                } else if current.is_null() || !same_json_type(&current, incoming) {
                    incoming.clone()
                } else {
                    match (current, incoming) {
                        (Value::Array(mut base), Value::Array(extra)) => {
                            base.extend(extra.iter().cloned());
                            Value::Array(base)
                        }
                        (Value::Object(mut base), Value::Object(extra)) => {
                            // JsonObject::merge(..., true) is intentionally shallow.
                            for (key, value) in extra {
                                base.insert(key.clone(), value.clone());
                            }
                            Value::Object(base)
                        }
                        (current, _) => current,
                    }
                }
            } else if method.eq_ignore_ascii_case("override") && !incoming.is_null() {
                incoming.clone()
            } else {
                current
            };
            merged.insert(name.clone(), next);
        }
    }

    Ok(Value::Object(merged))
}

/// Literal `MonsterDatabase::mergeFinalParameters` semantics. Scripts and
/// skill lists append; all other values use recursive `jsonMerge`.
fn merge_final_parameters(parameters: &[&Value]) -> Result<Value> {
    let mut merged = JsonMap::new();
    for parameters in parameters {
        let object = parameters
            .as_object()
            .context("monster parameters must be an object")?;
        for (name, incoming) in object {
            let current = merged.remove(name).unwrap_or(Value::Null);
            let next = if matches!(
                name.as_str(),
                "scripts" | "skills" | "specialSkills" | "baseSkills"
            ) {
                let mut values = match current {
                    Value::Null => Vec::new(),
                    Value::Array(values) => values,
                    _ => bail!("monster parameter '{name}' must be an array"),
                };
                match incoming {
                    Value::Null => {}
                    Value::Array(extra) => values.extend(extra.iter().cloned()),
                    _ => bail!("monster parameter '{name}' must be an array"),
                }
                Value::Array(values)
            } else {
                merge(current, incoming.clone())
            };
            merged.insert(name.clone(), next);
        }
    }
    Ok(Value::Object(merged))
}

fn string_list(value: Option<&Value>, path: &str) -> Result<Vec<String>> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(value) => value
            .as_array()
            .with_context(|| format!("{path} must be an array"))?
            .iter()
            .enumerate()
            .map(|(index, value)| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .with_context(|| format!("{path}[{index}] must be a string"))
            })
            .collect(),
    }
}

fn choose_skills(
    parameters: Value,
    animator_config: Value,
    root: &VariantSources<'_>,
    random: &mut RandomSource,
) -> Result<(Value, Value)> {
    let object = parameters
        .as_object()
        .context("monster parameters must be an object")?;
    let has_split_skills =
        object.contains_key("baseSkills") || object.contains_key("specialSkills");
    let has_skills = object.contains_key("skills");
    if !has_split_skills && !has_skills {
        return Ok((parameters, animator_config));
    }

    let requested = object
        .get("skillCount")
        .and_then(Value::as_u64)
        .unwrap_or(2) as usize;
    let mut selected = Vec::new();

    if has_split_skills {
        let mut base = string_list(object.get("baseSkills"), "baseSkills")?;
        let mut special = string_list(object.get("specialSkills"), "specialSkills")?;
        while !base.is_empty() && selected.len() < requested {
            let index = random.u64_range(0, base.len() as u64 - 1) as usize;
            selected.push(base.remove(index));
        }
        while !special.is_empty() && selected.len() < requested {
            let index = random.u64_range(0, special.len() as u64 - 1) as usize;
            selected.push(special.remove(index));
        }
    } else {
        let mut available = string_list(object.get("skills"), "skills")?;
        let count = requested.min(available.len());
        for _ in 0..count {
            let index = random.u64_range(0, available.len() as u64 - 1) as usize;
            selected.push(available.remove(index));
        }
    }

    let mut all_parameters = vec![&parameters];
    let mut final_animator = animator_config;
    for name in &selected {
        if let Some(skill) = root.entities().monster_skill(name) {
            all_parameters.push(skill.parameters.as_ref());
            final_animator = merge(final_animator, skill.animation_parameters.as_ref().clone());
        }
    }
    let mut final_parameters = merge_final_parameters(&all_parameters)?;
    final_parameters["skills"] = Value::Array(selected.into_iter().map(Value::String).collect());
    Ok((final_parameters, final_animator))
}

#[derive(Debug)]
struct ResolvedMonsterVariant {
    parameters: Value,
    animation_path: String,
    animation_config: Value,
    part_tags: BTreeMap<String, String>,
    drop_pool: Value,
}

/// Reconstruct the deterministic portion of Vanilla `produceMonster`.  The
/// same RandomSource stream is used for category, random parts, skills and the
/// final drop pool; selectedParts overrides do not skip the random part draw.
fn resolve_variant(
    entity: &ServerEntity,
    archetype: &super::database::MonsterArchetype,
    root: &RustRoot,
) -> Result<ResolvedMonsterVariant> {
    resolve_variant_from(entity.seed, entity.parameters.as_ref(), archetype, &VariantSources { entities: root.entities(), assets: root.assets() })
}

/// The Monster's NetworkedAnimator as `Monster::Monster` and
/// `MonsterDatabase::monsterPortrait` set it up: part images, zoom, colors.
fn variant_animator(
    entities: &super::database::EntityDatabases,
    animation_config: &Value,
    animation_path: &str,
    part_tags: &BTreeMap<String, String>,
    parameters: &Value,
    seed: u64,
) -> Result<Animator> {
    let mut animator = Animator::new(animation_config, animation_path)?;
    for (part, image) in part_tags {
        animator.set_tag(Some(part), "partImage", Some(image))?;
    }
    animator.set_zoom(number(parameters, "scale", 1.0)?)?;

    let swaps = if let Some(value) = parameters.get("colorSwap").filter(|value| !value.is_null()) {
        value.clone()
    } else {
        let palette = parameters.get("colors").and_then(Value::as_str).unwrap_or("default");
        let choices = if let Some(choices) = entities.monster_color_choices(palette) {
            choices
        } else {
            tracing::error!(palette, "monster color palette is missing; using default");
            entities.monster_color_choices("default").context("default monster color palette is missing")?
        };
        if choices.is_empty() {
            bail!("monster color palette '{palette}' is empty");
        }
        let index = crate::worldgen::random::static_i32_range(0, choices.len() as i32 - 1, &[StaticPart::U64(seed)]);
        choices[index as usize].clone()
    };
    if let Some(swaps) = swaps.as_object() {
        if !swaps.is_empty() {
            let mut directives = String::from("replace");
            for (from, to) in swaps {
                directives.push(';');
                directives.push_str(from);
                directives.push('=');
                directives.push_str(to.as_str().context("color replacement")?);
            }
            animator.set_directives(&directives);
        }
    }
    Ok(animator)
}

/// Vanilla `MonsterDatabase::monsterPortrait(monsterVariant(type, 0, parameters))`
/// as Drawable JSON (root.monsterPortrait).
pub(crate) fn monster_type_portrait(root: &RustRoot, type_name: &str, unique_parameters: &Value) -> Result<Vec<Value>> {
    let archetype = root.entities().monster(type_name).with_context(|| format!("unknown monster type '{type_name}'"))?;
    let sources = VariantSources { entities: root.entities(), assets: root.assets() };
    let variant = resolve_variant_from(0, unique_parameters, archetype, &sources)?;
    let animator = variant_animator(root.entities(), &variant.animation_config, &variant.animation_path, &variant.part_tags, &variant.parameters, 0)?;
    Ok(animator.drawables(root.assets())?.into_iter().map(|mut drawable| {
        drawable.scale(8.0);
        drawable.to_json()
    }).collect())
}

/// `MonsterVariant::animatorConfig` for a net-loaded Monster
/// (`MonsterDatabase::readMonsterVariant`): the client's NetworkedAnimator
/// layout for its first net state.
pub(crate) fn monster_animator_config(root: &RustRoot, type_name: &str, seed: u64, unique_parameters: &Value) -> Result<Value> {
    let archetype = root.entities().monster(type_name).with_context(|| format!("unknown monster type '{type_name}'"))?;
    let sources = VariantSources { entities: root.entities(), assets: root.assets() };
    Ok(resolve_variant_from(seed, unique_parameters, archetype, &sources)?.animation_config)
}

/// The databases `produceMonster` reads (usable without a full RustRoot).
pub(crate) struct VariantSources<'a> {
    pub entities: &'a super::database::EntityDatabases,
    pub assets: &'a crate::assets::AssetDatabase,
}
impl VariantSources<'_> {
    fn entities(&self) -> &super::database::EntityDatabases { self.entities }
    fn assets(&self) -> &crate::assets::AssetDatabase { self.assets }
}

/// Vanilla `MonsterDatabase::monsterVariant(type, seed).parameters`
/// (root.monsterParameters / monsterMovementSettings).
pub(crate) fn monster_variant_parameters(sources: &VariantSources<'_>, type_name: &str, seed: u64) -> Result<Value> {
    let archetype = sources.entities.monster(type_name).with_context(|| format!("unknown monster type '{type_name}'"))?;
    Ok(resolve_variant_from(seed, &json!({}), archetype, sources)?.parameters)
}

fn resolve_variant_from(
    seed: u64,
    unique_parameters: &Value,
    archetype: &super::database::MonsterArchetype,
    root: &VariantSources<'_>,
) -> Result<ResolvedMonsterVariant> {
    let mut random = RandomSource::new(seed);
    if archetype.categories.is_empty() {
        bail!("monster type '{}' has no categories", archetype.name);
    }
    let category_index = random.u64_range(0, archetype.categories.len() as u64 - 1) as usize;
    let category = &archetype.categories[category_index];

    let selected_overrides = match unique_parameters.get("selectedParts") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_object()
                .context("selectedParts must be an object")?,
        ),
    };
    let mut selected_parts = Vec::with_capacity(archetype.parts.len());
    for part_type in archetype.parts.iter() {
        let choices = root
            .entities()
            .monster_part_choices(category, part_type)
            .with_context(|| {
                format!("monster category '{category}' has no part type '{part_type}'")
            })?;
        if choices.is_empty() {
            bail!("monster category '{category}' part type '{part_type}' has no choices");
        }

        // Vanilla draws a random part first and only then applies selectedParts.
        let random_index = random.u64_range(0, choices.len() as u64 - 1) as usize;
        let random_part = choices
            .values()
            .nth(random_index)
            .context("random monster part index is out of bounds")?;
        let selected = if let Some(name) = selected_overrides
            .and_then(|object| object.get(part_type))
            .and_then(Value::as_str)
        {
            choices.get(name).with_context(|| {
                format!("selected monster part '{name}' is missing for category '{category}' type '{part_type}'")
            })?
        } else {
            random_part
        };
        selected_parts.push(selected.clone());
    }

    let mut part_tags = BTreeMap::new();
    for part in &selected_parts {
        let frames = part
            .frames
            .as_object()
            .context("monster part frames must be an object")?;
        for (animation_part, frame) in frames {
            let frame = frame.as_str().with_context(|| {
                format!(
                    "monster part '{}' frame '{animation_part}' must be a string",
                    part.name
                )
            })?;
            let resolved = AssetReference::relative_to(part.path.as_ref(), frame)?.join();
            part_tags.insert(animation_part.clone(), resolved);
        }
    }

    let overrides = archetype
        .part_parameter_overrides
        .as_object()
        .context("part parameter overrides must be an object")?;
    let mut part_parameter_sets = Vec::with_capacity(selected_parts.len() * 2);
    for part in &selected_parts {
        part_parameter_sets.push(part.parameters.as_ref());
        if let Some(override_parameters) = overrides.get(part.name.as_ref()) {
            if !override_parameters.is_object() {
                bail!("part parameter override '{}' must be an object", part.name);
            }
            part_parameter_sets.push(override_parameters);
        }
    }

    let merged_parts = merge_part_parameters(
        archetype.part_parameter_description.as_ref(),
        &part_parameter_sets,
    )?;
    let mut parameters =
        merge_final_parameters(&[archetype.base_parameters.as_ref(), &merged_parts])?;
    parameters = merge(parameters, unique_parameters.clone());

    let animation_path = AssetReference::relative_to(&archetype.path, &archetype.animation)?.join();
    let animator_config = root.assets().read_json(&animation_path)?.as_ref().clone();
    let (parameters, mut animator_config) =
        choose_skills(parameters, animator_config, root, &mut random)?;
    animator_config = merge(
        animator_config,
        parameters
            .get("animationCustom")
            .cloned()
            .unwrap_or_else(|| json!({})),
    );

    let mut drop_pool = parameters
        .get("dropPools")
        .cloned()
        .unwrap_or_else(|| archetype.drop_pools.as_ref().clone());
    if let Some(choices) = drop_pool.as_array() {
        drop_pool = if choices.is_empty() {
            Value::Null
        } else {
            choices[random.u64_range(0, choices.len() as u64 - 1) as usize].clone()
        };
    }

    Ok(ResolvedMonsterVariant {
        parameters,
        animation_path,
        animation_config: animator_config,
        part_tags,
        drop_pool,
    })
}

pub fn prepare(entity: &mut ServerEntity, root: &RustRoot, world_level: f32) -> Result<()> {
    if entity.class == ServerEntityClass::Npc { return super::npc::prepare(entity, root, world_level); }
    if !matches!(
        entity.class,
        ServerEntityClass::Monster | ServerEntityClass::Critter
    ) || entity.creature.is_some()
    {
        return Ok(());
    }

    let archetype = root
        .entities()
        .monster(&entity.archetype)
        .context("unknown creature archetype")?;
    let variant = resolve_variant(entity, archetype, root)?;
    let parameters = variant.parameters.clone();

    let scale = number(&parameters, "scale", 1.0)?;
    let animator = variant_animator(root.entities(), &variant.animation_config, &variant.animation_path, &variant.part_tags, &parameters, entity.seed)?;

    let mut movement = super::movement::merge_actor_movement_parameters(
        root.entities().default_actor_movement(),
        parameters.get("movementSettings").unwrap_or(&Value::Null),
    )?;
    for key in ["standingPoly", "crouchingPoly"] {
        if let Some(points) = movement.get_mut(key).and_then(Value::as_array_mut) {
            for point in points {
                let point_value = vec2(point)?;
                *point = json!([point_value.x * scale, point_value.y * scale]);
            }
        }
    }
    let mass = number(&movement, "mass", 1.0)? * number(&parameters, "weightMultiplier", 1.0)?;
    movement["mass"] = json!(mass);
    if movement.get("physicsEffectCategories").is_none_or(Value::is_null) {
        movement["physicsEffectCategories"] = json!(["monster"]);
    }
    let polygon = movement
        .get("standingPoly")
        .and_then(Value::as_array)
        .context("creature requires standingPoly")?
        .iter()
        .map(vec2)
        .collect::<Result<Vec<_>>>()?;
    let (body, profile) = super::database::compile_actor_movement(
        &movement,
        &parameters,
        root.entities().default_movement(),
    )?;

    let mut status = super::status::StatusControllerState::from_config(
        parameters
            .get("statusSettings")
            .context("creature statusSettings")?,
    )?;
    // Monster::init: m_monsterLevel is the createMonster level (world.spawnMonster
    // "level", Spawner level), else the World threat level. A "level" in the
    // variant parameters (dungeon brushes: lunarbase moontant "level": 1) is not
    // the monster level.
    let level = world_level;
    if !level.is_finite() { bail!("non-finite creature monsterLevel"); }
    let function_name = parameters
        .get("healthLevelFunction")
        .and_then(Value::as_str)
        .unwrap_or("monsterLevelHealthMultiplier");
    let health_function = root
        .entities()
        .named_function(function_name)
        .with_context(|| format!("missing creature health function '{function_name}'"))?;
    let health_multiplier = number(&parameters, "healthMultiplier", 1.0)? as f64
        * evaluate_health_function(health_function, level as f64)?;
    if !health_multiplier.is_finite()
        || health_multiplier < 0.0
        || health_multiplier > f32::MAX as f64
    {
        bail!("invalid creature health multiplier");
    }
    status.set_persistent_effects(
        root.entities().status_effects_arc().as_ref(),
        "innate",
        vec![super::status::PersistentStatusEffect::Modifier(
            super::status::StatModifier::BaseMultiplier {
                stat: "maxHealth".into(),
                base_multiplier: health_multiplier as f32,
            },
        )],
    )?;

    let scripts = string_list(parameters.get("scripts"), "creature scripts")?;
    let team_type = super::wire::team_type_code(
        parameters
            .get("damageTeamType")
            .and_then(Value::as_str)
            .unwrap_or("enemy"),
    )?;
    let team = u16::try_from(
        parameters
            .get("damageTeam")
            .and_then(Value::as_u64)
            .unwrap_or(2),
    )?;

    entity.body = body;
    entity.movement = profile;
    entity.status = status;
    entity.movement_runtime.mass = mass;
    entity.movement_runtime.collision_bounds = entity.movement.collision_bounds;
    entity.vitals.maximum_health = crate::entity::database::health_maximum(&entity.status);
    entity.vitals.health = entity.status.stats.resource("health");
    entity.vitals.invulnerable = entity.status.stats.stat_positive("invulnerable");
    entity.persistent = parameters
        .get("persistent")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    entity.keep_alive = parameters
        .get("keepAlive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    entity.script = if scripts.is_empty() {
        None
    } else {
        Some(EntityScriptSpec {
            context: ScriptContextKind::Monster,
            scripts: scripts.into(),
            config: Arc::new(parameters.clone()),
            parameters: entity.parameters.clone(),
            initial_update_delta: u32::try_from(
                parameters
                    .get("initialScriptDelta")
                    .and_then(Value::as_u64)
                    .unwrap_or(5),
            )?,
        })
    };
    let combat = creature_combat(root, &parameters, level, &polygon)?;
    entity.creature = Some(Box::new(CreatureState {
        animator,
        polygon: polygon.into(),
        reversed: archetype.reversed,
        level,
        team_type,
        team,
        damage_on_touch: false,
        aggressive: false,
        death_particle: String::new(),
        physics_forces: Vec::new(),
        physics_force_regions: Vec::new(),
        death_sound: String::new(),
        name: None,
        type_label: parameters.get("shortdescription").and_then(Value::as_str)
            .or(Some(archetype.short_description.as_ref()).filter(|label| !label.is_empty())).map(str::to_owned),
        display_nametag: false,
        chat: (0, String::new(), String::new()),
        interactive: false,
        damage_bar: 0,
        drop_pool: variant.drop_pool,
        active_skill_name: String::new(),
        mouth_offset: parameters
            .get("mouthOffset")
            .map(vec2)
            .transpose()?
            .map(|p| Vec2::new(p.x / 8.0, p.y / 8.0))
            .unwrap_or(Vec2::new(0.0, 0.0)),
        animation_parameters: BTreeMap::new(),
        last_wire: None,
        effect_animators: BTreeMap::new(),
        combat,
        npc: None,
    }));
    Ok(())
}

pub(super) fn maybe_string(v: Option<&str>) -> NetState {
    NetState::scalar(net::bytes(|w| {
        w.write_bool(v.is_some());
        if let Some(v) = v {
            w.write_string(v);
        }
    }))
}
pub(super) fn json(v: &Value) -> Result<NetState> {
    let mut w = crate::network::protocol::data_stream::DataWriter::new();
    w.write_json(v)?;
    Ok(NetState::scalar(w.into_inner()))
}
pub(super) fn fixed(v: f32, q: f32) -> Result<NetState> {
    let mut w = crate::network::protocol::data_stream::DataWriter::new();
    super::actor_wire::write_fixed(&mut w, v, q)?;
    Ok(NetState::scalar(w.into_inner()))
}

/// ActorMovementController and StatusController NetElement groups shared by
/// Monster and NPC net states (dynamic status-effect animators included).
/// `MovementController` NetElementGroup (16 elements), shared by every
/// entity with a MovementController.
pub(super) fn movement_controller_fields(mc: &crate::entity::physics::MovementController, p: [f32; 2], v: [f32; 2]) -> Result<Vec<NetState>> {
    let sticking = match mc.sticking_direction {
        Some(d) => NetState::scalar(net::bytes(|w| { w.write_bool(true); w.write_f32(d); })),
        None => net::boolean(false),
    };
    Ok(vec![
        NetState::scalar(net::bytes(|w| {
            let poly = mc.collision_poly();
            w.write_vlq_u64(poly.vertexes.len() as u64);
            for vertex in &poly.vertexes {
                w.write_f32(vertex[0]);
                w.write_f32(vertex[1]);
            }
        })),
        net::float(mc.mass()),
        fixed(p[0], 0.0125)?,
        fixed(p[1], 0.0125)?,
        fixed(v[0], 0.00625)?,
        fixed(v[1], 0.00625)?,
        fixed(mc.rotation, 0.01)?,
        net::boolean(mc.colliding),
        net::boolean(mc.collision_stuck),
        net::boolean(mc.null_colliding),
        sticking,
        net::boolean(mc.on_ground),
        net::boolean(mc.zero_g),
        // m_surfaceMovingCollision (MovingCollisionId: entity, VlqS index)
        // and the position relative to it, for slaves riding along.
        NetState::scalar(net::bytes(|w| {
            w.write_bool(mc.surface_moving_collision.is_some());
            if let Some((entity, index)) = mc.surface_moving_collision {
                w.write_i32(entity);
                w.write_vlq_size(Some(index));
            }
        })),
        fixed(mc.relative_surface_moving_collision_position[0], 0.0125)?,
        fixed(mc.relative_surface_moving_collision_position[1], 0.0125)?,
    ])
}

pub(super) fn actor_groups(entity: &ServerEntity, c: &CreatureState) -> Result<(NetState, NetState)> {
    let m = &entity.movement_runtime;
    let p = entity.transform.position;
    let v = entity.transform.velocity;
    let direction = NetState::scalar(vec![u8::from(entity.transform.facing > 0)]);
    // All members are separate NetElements, including flags and optional
    // data (MovementController then ActorMovementController order).
    let movement_group = match m.actor.as_deref() {
        Some(a) => {
            let mut fields = movement_controller_fields(&a.mc, [p.x, p.y], [v.x, v.y])?;
            fields.extend([
                net::boolean(a.walking),
                net::boolean(a.running),
                NetState::scalar(vec![u8::from(a.moving_direction > 0)]),
                direction,
                net::boolean(a.crouching),
                net::boolean(a.flying),
                net::boolean(a.falling),
                net::boolean(a.can_jump),
                net::boolean(a.jumping),
                net::boolean(a.ground_movement),
                net::boolean(a.liquid_movement),
                // anchorState: Maybe<EntityAnchorState> (entityId, vlqS index).
                match a.anchor_state {
                    Some((entity, index)) => NetState::scalar(net::bytes(|w| {
                        w.write_bool(true);
                        w.write_i32(entity);
                        w.write_vlq_size(Some(index));
                    })),
                    None => net::boolean(false),
                },
            ]);
            fields
        }
        // Spawn frame, before the first ActorMovementController tick.
        None => {
            let moving = v.x != 0.0;
            let flying = !entity.movement.movement.gravity_enabled;
            let controls = m.actor_controls;
            vec![
        NetState::scalar(net::bytes(|w| {
            w.write_vlq_u64(c.polygon.len() as u64);
            for p in c.polygon.iter() {
                w.write_f32(p.x);
                w.write_f32(p.y);
            }
        })),
        net::float(m.mass),
        fixed(p.x, 0.0125)?,
        fixed(p.y, 0.0125)?,
        fixed(v.x, 0.00625)?,
        fixed(v.y, 0.00625)?,
        fixed(0.0, 0.01)?,
        net::boolean(m.colliding),
        net::boolean(m.collision_stuck),
        net::boolean(m.null_colliding),
        net::boolean(false),
        net::boolean(m.on_ground),
        net::boolean(m.zero_g),
        net::boolean(false),
        fixed(0.0, 0.0125)?,
        fixed(0.0, 0.0125)?,
        net::boolean(controls.map(|c| c.walking).unwrap_or(moving && m.on_ground)),
        net::boolean(
            controls
                .map(|c| c.running)
                .unwrap_or(moving && m.on_ground && v.x.abs() > entity.movement.walk_speed),
        ),
        NetState::scalar(vec![u8::from(
            controls
                .map(|c| c.moving_direction > 0)
                .unwrap_or(v.x >= 0.0),
        )]),
        direction,
        net::boolean(controls.is_some_and(|c| c.crouching)),
        net::boolean(controls.map(|c| c.flying).unwrap_or(flying)),
        net::boolean(!m.on_ground && v.y < 0.0),
        net::boolean(m.on_ground),
        net::boolean(
            controls
                .map(|c| c.jumping)
                .unwrap_or(!m.on_ground && v.y > 0.0),
        ),
        net::boolean(m.on_ground),
        net::boolean(entity.last_liquid_percentage >= entity.movement.minimum_liquid_percentage),
        net::boolean(false),
            ]
        }
    };
    let mut status = entity.status.wire_fields()?;
    let mut dynamic = BTreeMap::new();
    for (i, (_, (path, animator))) in c.effect_animators.iter().enumerate() {
        dynamic.insert(
            i as u64 + 1,
            NetState::Animator {
                config: net::bytes(|w| {
                    w.write_bool(true);
                    w.write_string(path);
                })
                .into(),
                state: Box::new(animator.net_state()),
            },
        );
    }
    status.push(NetState::Elements(dynamic));
    Ok((NetState::Group(movement_group), NetState::Group(status)))
}

pub fn state(entity: &ServerEntity) -> Result<NetState> {
    let c = entity
        .creature
        .as_ref()
        .context("creature wire state was not prepared")?;
    if c.npc.is_some() { return super::npc::state(entity, c); }
    let mut fields = vec![
        maybe_string(entity.unique_id.as_deref()),
        NetState::scalar(net::bytes(|w| {
            w.write_u8(c.team_type);
            w.write_u16(c.team);
        })),
        NetState::scalar(net::bytes(|w| {
            w.write_bool(true);
            w.write_f32(c.level);
        })),
        net::boolean(c.damage_on_touch),
        NetState::scalar(crate::combat::source::write_damage_source_list(&c.combat.damage_sources)?),
        net::boolean(c.aggressive),
        net::boolean(c.combat.knocked_out),
        net::string(&c.death_particle),
        net::string(&c.death_sound),
        net::string(&c.active_skill_name),
        maybe_string(c.name.as_deref()),
        net::boolean(c.display_nametag),
        json(&c.drop_pool)?,
        if c.physics_forces.is_empty() { net::uint(0) } else { NetState::scalar(c.physics_forces.clone()) },
        c.animator.net_state(),
    ];
    let (movement, status) = actor_groups(entity, c)?;
    fields.push(movement);
    fields.push(status);
    fields.push(net::uint(0)); // EffectEmitter activeSources: empty set until effects add sources.
    fields.extend([
        net::uint(c.chat.0),
        net::string(&c.chat.1),
        net::string(&c.chat.2),
        NetState::scalar(vec![c.damage_bar]),
        net::boolean(c.interactive),
        // m_animationDamageParts: NetElementData<StringSet>.
        NetState::scalar(net::bytes(|w| {
            w.write_vlq_u64(c.combat.animation_damage_parts.len() as u64);
            for part in &c.combat.animation_damage_parts { w.write_string(part); }
        })),
    ]);
    let mut w = crate::network::protocol::data_stream::DataWriter::new();
    w.write_vlq_u64(c.animation_parameters.len() as u64);
    for (k, v) in &c.animation_parameters {
        w.write_u8(0);
        w.write_string(k);
        w.write_json(v)?;
    }
    fields.push(NetState::Map(w.into_inner().into()));
    Ok(NetState::Group(fields))
}

/// Combat members of Vanilla `MonsterVariant` (MonsterDatabase::monsterVariant)
/// and `Monster` that the server needs for hits, knockout and drops.
fn creature_combat(root: &RustRoot, parameters: &Value, level: f32, polygon: &[Vec2<f32>]) -> Result<CreatureCombat> {
    let power_function_name = parameters
        .get("powerLevelFunction")
        .and_then(Value::as_str)
        .unwrap_or("monsterLevelPowerMultiplier");
    let power_function = root
        .entities()
        .named_function(power_function_name)
        .with_context(|| format!("missing creature power function '{power_function_name}'"))?;
    let level_power_multiplier = evaluate_health_function(power_function, level as f64)? as f32;
    if !level_power_multiplier.is_finite() {
        bail!("invalid creature power multiplier");
    }
    // Vanilla: selfDamagePoly, else movementSettings.standingPoly.
    let self_damage_poly = match parameters.get("selfDamagePoly").filter(|v| !v.is_null()) {
        Some(poly) => crate::combat::geometry::poly_from_json(poly)?,
        None => match parameters.get("movementSettings").and_then(|m| m.get("standingPoly")).filter(|v| !v.is_null()) {
            Some(poly) => crate::combat::geometry::poly_from_json(poly)?,
            None => crate::combat::geometry::Poly::new(polygon.to_vec()),
        },
    };
    // metaBoundBox only drives Flux's broad phase (Vanilla's entity map uses
    // it the same way); fall back to the hit poly bounds when absent.
    let meta_bound_box = match parameters.get("metaBoundBox").and_then(Value::as_array) {
        Some(values) if values.len() == 4 => {
            let mut out = [0.0f32; 4];
            for (slot, value) in out.iter_mut().zip(values) {
                *slot = value.as_f64().context("metaBoundBox entries must be numbers")? as f32;
            }
            out
        }
        _ => self_damage_poly.bound_box().unwrap_or([0.0, 0.0, 0.0, 0.0]),
    };
    let knockout_animation_states = parameters
        .get("knockoutAnimationStates")
        .and_then(Value::as_object)
        .map(|states| {
            states
                .iter()
                .map(|(k, v)| Ok((k.clone(), v.as_str().context("knockout animation state must be a string")?.to_owned())))
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?
        .unwrap_or_default();
    Ok(CreatureCombat {
        damage_sources: Vec::new(),
        animation_damage_parts: Default::default(),
        animation_damage_part_configs: Arc::new(parameters.get("animationDamageParts").and_then(Value::as_object)
            .map(|parts| parts.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default()),
        touch_damage: parameters.get("touchDamage").cloned().unwrap_or(Value::Null),
        touch_damage_multiplier: number(parameters, "touchDamageMultiplier", 1.0)?,
        level_power_multiplier,
        self_damage_poly,
        meta_bound_box,
        knocked_out: false,
        knockout_timer: 0.0,
        knockout_time: number(parameters, "knockoutTime", 1.0)?,
        knockout_effect: parameters.get("knockoutEffect").and_then(Value::as_str).unwrap_or("").to_owned(),
        knockout_animation_states,
        death_damage_source_kinds: Default::default(),
    })
}

/// `World::lineTileCollisionPoint` with the default collision set: the
/// collision point and the tile normal.
pub type LineCollisionPoint<'a> = dyn FnMut(Vec2<f32>, Vec2<f32>) -> Result<Option<(Vec2<f32>, [i32; 2])>> + 'a;

/// Vanilla `Monster::damageSources`: script damage sources, touch damage
/// (rotated with the movement controller) and active animation damage parts
/// transformed by their anchor part (with optional line collision bounces).
pub fn damage_sources(entity: &ServerEntity, line_collision: &mut LineCollisionPoint<'_>) -> Result<Vec<crate::combat::DamageSource>> {
    use crate::combat::{DamageArea, Knockback, geometry as geo};
    let Some(c) = entity.creature.as_ref() else { return Ok(Vec::new()); };
    // Npc::damageSources: equipped tool damage sources plus touch damage.
    if c.npc.is_some() { return super::npc::damage_sources(entity, c); }
    let mut sources = c.combat.damage_sources.clone();
    let power = c.combat.level_power_multiplier * entity.status.stats.stat("powerMultiplier");
    if c.damage_on_touch && !c.combat.touch_damage.is_null() {
        let mut source = crate::combat::DamageSource::from_json(&c.combat.touch_damage)?;
        let rotation = entity.movement_runtime.actor.as_ref().map_or(0.0, |actor| actor.rotation());
        if let DamageArea::Poly(poly) = &mut source.damage_area { if rotation != 0.0 { poly.rotate(rotation); } }
        source.damage *= c.combat.touch_damage_multiplier * power;
        source.source_entity_id = entity.handle.id.0;
        source.team = team(entity)?;
        sources.push(source);
    }
    if c.combat.animation_damage_parts.is_empty() { return Ok(sources); }
    let position = entity.transform.position;
    let animator = &c.animator;
    for (part, config) in c.combat.animation_damage_part_configs.iter() {
        if !c.combat.animation_damage_parts.contains(part) { continue; }
        let anchor = config.get("anchorPart").and_then(Value::as_str)
            .with_context(|| format!("animationDamageParts.{part} requires anchorPart"))?;
        let mut ds = crate::combat::DamageSource::from_json(config.get("damageSource")
            .with_context(|| format!("animationDamageParts.{part} requires damageSource"))?)?;
        ds.damage *= power;
        let m = animator.part_transformation(anchor)?;
        let flipped = animator.flipped();
        let center = animator.flipped_relative_center_line();
        let tp = |p: geo::V| { let r = super::animator::affine_point(m, [p.x, p.y]); geo::v(r[0], r[1]) };
        match &mut ds.damage_area {
            DamageArea::Poly(poly) => {
                for p in &mut poly.vertexes { *p = tp(*p); }
                if flipped {
                    // PolyF::flipHorizontal: mirror and reverse (stays CCW).
                    for p in &mut poly.vertexes { p.x = 2.0 * center - p.x; }
                    poly.vertexes.reverse();
                }
            }
            DamageArea::Line(line) => {
                line.min = tp(line.min);
                line.max = tp(line.max);
                if flipped { line.min.x = 2.0 * center - line.min.x; line.max.x = 2.0 * center - line.max.x; }
            }
        }
        if let Knockback::Directional(k) = ds.knockback {
            let r = super::animator::affine_point(m, [k.x, k.y]);
            ds.knockback = Knockback::Directional(geo::v(if flipped { -r[0] } else { r[0] }, r[1]));
        }
        let line = match &ds.damage_area { DamageArea::Line(line) => Some(*line), DamageArea::Poly(_) => None };
        let Some(line) = line else { sources.push(ds); continue; };
        // Vanilla only emits line parts with checkLineCollision.
        if !config.get("checkLineCollision").and_then(Value::as_bool).unwrap_or(false) { continue; }
        let mut world_line = line.translated(position);
        let mut length = world_line.length();
        let mut bounces = config.get("bounces").and_then(Value::as_i64).unwrap_or(0);
        while let Some((point, normal)) = line_collision(world_line.min, world_line.max)? {
            world_line = geo::Line2::new(world_line.min, point);
            ds.damage_area = DamageArea::Line(world_line.translated(geo::v(-position.x, -position.y)));
            length -= world_line.length();
            bounces -= 1;
            if bounces >= 0 && length > 0.0 {
                sources.push(ds.clone());
                let dir = geo::normalized(world_line.diff());
                let n = geo::v(normal[0] as f32, normal[1] as f32);
                let dot = dir.x * n.x + dir.y * n.y;
                let reflection = geo::v(dir.x - 2.0 * dot * n.x, dir.y - 2.0 * dot * n.y);
                if let Knockback::Directional(k) = ds.knockback {
                    // reflection.angleBetween(direction): unsigned acos.
                    let rn = geo::normalized(reflection);
                    let angle = (rn.x * dir.x + rn.y * dir.y).clamp(-1.0, 1.0).acos();
                    let (sin, cos) = angle.sin_cos();
                    ds.knockback = Knockback::Directional(geo::v(k.x * cos - k.y * sin, k.x * sin + k.y * cos));
                }
                world_line.min = point;
                world_line.max = geo::add(point, geo::mul(reflection, length));
                ds.damage_area = DamageArea::Line(world_line.translated(geo::v(-position.x, -position.y)));
            } else {
                break;
            }
        }
        sources.push(ds);
    }
    Ok(sources)
}

/// Vanilla `Entity::getTeam` for a creature.
pub fn team(entity: &ServerEntity) -> Result<crate::combat::EntityDamageTeam> {
    match entity.creature.as_ref() {
        Some(c) => crate::combat::EntityDamageTeam::from_wire(c.team_type, c.team),
        None => Ok(crate::combat::EntityDamageTeam::default()),
    }
}

/// Vanilla `Monster::hitPoly`: the self damage
/// poly rotated by the movement controller rotation, then translated.
pub fn hit_poly(entity: &ServerEntity) -> Option<crate::combat::geometry::Poly> {
    let c = entity.creature.as_ref()?;
    let mut poly = c.combat.self_damage_poly.clone();
    poly.rotate(entity.movement_runtime.actor.as_ref().map_or(0.0, |actor| actor.rotation()));
    poly.translate(entity.transform.position);
    Some(poly)
}

/// Vanilla `Monster::knockout`.
pub fn knockout(entity: &mut ServerEntity) {
    let Some(c) = entity.creature.as_mut() else { return; };
    c.combat.knocked_out = true;
    c.combat.knockout_timer = c.combat.knockout_time;
    c.damage_on_touch = false;
    let effect = c.combat.knockout_effect.clone();
    if !effect.is_empty() {
        if let Err(error) = c.animator.callback("setEffectEnabled", &[json!(effect), json!(true)]) {
            tracing::warn!(%effect, %error, "knockoutEffect rejected by the animator");
        }
    }
    for (group, state) in c.combat.knockout_animation_states.clone() {
        if let Err(error) = c.animator.set_state(&group, &state, false) {
            tracing::warn!(%group, %state, %error, "knockout animation state rejected");
        }
    }
    entity.mark_dirty();
}

impl CreatureState {
    pub fn refresh_effect_animators(
        &mut self,
        status: &super::status::StatusControllerState,
        root: &RustRoot,
    ) -> Result<()> {
        let mut wanted = BTreeMap::new();
        if let Some(path) = &status.primary_animation_config {
            wanted.insert(String::new(), path.clone());
        }
        for effect in status.unique_effects() {
            if let Some(path) = &effect.definition.animation_config {
                wanted.insert(effect.definition.name.to_string(), path.to_string());
            }
        }
        self.effect_animators
            .retain(|key, _| wanted.contains_key(key));
        for (key, path) in wanted {
            if !self.effect_animators.contains_key(&key) {
                let config = root.assets().read_json(&path)?;
                self.effect_animators
                    .insert(key, (path.clone(), Animator::new(&config, &path)?));
            }
        }
        Ok(())
    }
    pub fn callback(&mut self, name: &str, args: &[Value]) -> Result<Value> {
        let text = |i: usize| {
            args.get(i)
                .and_then(Value::as_str)
                .context("monster string argument")
        };
        let flag = |i: usize| {
            args.get(i)
                .and_then(Value::as_bool)
                .context("monster bool argument")
        };
        match name {
            // Monster `setPhysicsForces` (replicated; applied by clients).
            "setPhysicsForces" => {
                let list = args.first().and_then(Value::as_array).cloned().unwrap_or_default();
                self.physics_forces = if list.is_empty() { Vec::new() } else { super::physics::force_regions::encode_force_regions(&list)? };
                self.physics_force_regions = list.iter().map(super::physics::force_regions::ForceRegion::from_json).collect::<Result<_>>()?;
            }
            "setDeathParticleBurst" => {
                self.death_particle = args
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            }
            "setDeathSound" => {
                self.death_sound = args
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            }
            "setName" => self.name = args.first().and_then(Value::as_str).map(str::to_owned),
            // MonsterCallbacks say(line, tags) / sayPortrait(line, portrait, tags):
            // replaceTags(tags, strict = false), then addChatMessage if non-empty.
            "say" | "sayPortrait" => {
                let (portrait, tags) = if name == "say" { (String::new(), args.get(1)) } else { (text(1)?.to_owned(), args.get(2)) };
                let mut line = text(0)?.to_owned();
                if let Some(tags) = tags.and_then(Value::as_object) {
                    for (tag, value) in tags {
                        let value = match value { Value::String(v) => v.clone(), Value::Null => continue, other => other.to_string() };
                        line = line.replace(&format!("<{tag}>"), &value);
                    }
                }
                if line.is_empty() { return Ok(Value::Bool(false)); }
                self.chat = (self.chat.0.wrapping_add(1), line, portrait);
                return Ok(Value::Bool(true));
            }
            "setDisplayNametag" => self.display_nametag = flag(0)?,
            "setInteractive" => self.interactive = flag(0)?,
            "setAggressive" => self.aggressive = flag(0)?,
            "setDamageOnTouch" => self.damage_on_touch = flag(0)?,
            // Vanilla: m_damageSources.set(damageSources.value().transformed(construct<DamageSource>())).
            "setDamageSources" => {
                self.combat.damage_sources = match args.first() {
                    None | Some(Value::Null) => Vec::new(),
                    // An empty Lua table may arrive as an empty JSON object.
                    Some(Value::Object(map)) if map.is_empty() => Vec::new(),
                    Some(value) => value
                        .as_array()
                        .context("setDamageSources expects a list")?
                        .iter()
                        .map(crate::combat::DamageSource::from_json)
                        .collect::<Result<_>>()?,
                };
            }
            // Vanilla: m_animationDamageParts.set(StringSet).
            "setDamageParts" => {
                self.combat.animation_damage_parts = match args.first() {
                    None | Some(Value::Null) => Default::default(),
                    Some(Value::Object(map)) if map.is_empty() => Default::default(),
                    Some(value) => value
                        .as_array()
                        .context("setDamageParts expects a list of part names")?
                        .iter()
                        .map(|part| part.as_str().map(str::to_owned).context("damage part name must be a string"))
                        .collect::<Result<_>>()?,
                };
            }
            // Vanilla: setTeam(EntityDamageTeam(team)).
            "setDamageTeam" => {
                let team = crate::combat::EntityDamageTeam::from_json(args.first().context("setDamageTeam expects a team")?)?;
                self.team_type = team.team_type as u8;
                self.team = team.team;
            }
            "setDamageBar" => {
                self.damage_bar = match text(0)?.to_ascii_lowercase().as_str() {
                    "default" => 0,
                    "none" => 1,
                    "special" => 2,
                    _ => bail!("unknown damage bar type"),
                }
            }
            "setActiveSkillName" => {
                self.active_skill_name = args
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
            }
            "setDropPool" => {
                self.drop_pool = args.first().cloned().unwrap_or(Value::Null);
            }
            "setAnimationParameter" => {
                self.animation_parameters.insert(
                    text(0)?.to_owned(),
                    args.get(1).cloned().unwrap_or(Value::Null),
                );
            }
            _ => bail!("unsupported creature callback {name}"),
        }
        Ok(Value::Null)
    }
}

// Linear/clamped functions cover stock creature health scaling. Reject other
// interpolation modes rather than silently changing mod-defined health.
pub(crate) fn evaluate_health_function(config: &Value, x: f64) -> Result<f64> {
    let values = config.as_array().context("health function descriptor")?;
    if values.len() < 3
        || !values[0]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case("linear"))
        || !values[1]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case("clamp"))
    {
        bail!("C-WIRE-012: creature health function requires linear/clamp interpolation");
    }
    let mut points = Vec::new();
    for value in &values[2..] {
        let pair = value.as_array().context("health function point")?;
        if pair.len() != 2 {
            bail!("health function point needs two coordinates");
        }
        let a = pair[0].as_f64().context("health function x")?;
        let b = pair[1].as_f64().context("health function y")?;
        if !a.is_finite() || !b.is_finite() {
            bail!("non-finite health function point");
        }
        points.push((a, b));
    }
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    if points.windows(2).any(|p| p[0].0 == p[1].0) {
        bail!("duplicate health function index");
    }
    if x <= points[0].0 {
        return Ok(points[0].1);
    }
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if x <= b.0 {
            let t = (x - a.0) / (b.0 - a.0);
            return Ok(a.1 + (b.1 - a.1) * t);
        }
    }
    Ok(points.last().unwrap().1)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) fn sample_entity() -> ServerEntity {
        use super::super::{ai::*, model::*, movement::*};
        use crate::game::{EntityId, WorldStep};
        let movement=ActorMovementProfile::from_merged_config(&json!({
            "standingPoly":[[-0.5,0],[0.5,0],[0,1]],"mass":2,"gravityMultiplier":1,
            "bounceFactor":0,"stopOnFirstBounce":false,"maxMovementPerStep":0.4,"speedLimit":null,
            "liquidBuoyancy":0,"airBuoyancy":0,"airFriction":0,"liquidFriction":0,"normalGroundFriction":0,
            "collisionEnabled":true,"frictionEnabled":true,"gravityEnabled":true,
            "minimumLiquidPercentage":0.5,"liquidImpedance":0,"walkSpeed":2,"runSpeed":4,"flySpeed":5,
            "ambulatingGroundFriction":0,"groundForce":20,"airForce":20,"liquidForce":20,
            "airJumpProfile":{"jumpSpeed":8},"fallStatusSpeedMin":20
        })).unwrap();
        let status=super::super::status::StatusControllerState::from_config(&json!({
            "stats":{"maxHealth":{"baseValue":100}},"resources":{"health":{"maxStat":"maxHealth","initialValue":100}}
        })).unwrap();
        let position = Vec2::new(12.5, -0.03125);
        let spec = ServerEntitySpec {
            class: ServerEntityClass::Critter,
            archetype: Arc::from("fixture"),
            parameters: Arc::new(json!({})),
            seed: 1,
            unique_id: None,
            transform: EntityTransform {
                position,
                velocity: Vec2::new(1.0, -2.0),
                facing: 1,
            },
            body: EntityBody {
                half_width: 0.5,
                height: 1.0,
                mass: 2.0,
                gravity_multiplier: 1.0,
                walk_speed: 2.0,
                run_speed: 4.0,
                jump_speed: 8.0,
            },
            movement,
            status,
            script: None,
            vitals: EntityVitals {
                health: 100.0,
                maximum_health: 100.0,
                invulnerable: false,
            },
            persistent: false,
            keep_alive: false,
            activation_radius: 32.0,
            background_tick_interval: 60,
            brain: EntityBrain::new(BrainKind::PassiveCritter, position, BrainProfile::default()),
        };
        let mut entity = ServerEntity::from_spec(
            EntityHandle {
                id: EntityId(1),
                generation: 1,
            },
            spec,
            WorldStep(0),
        )
        .unwrap();
        entity.movement_runtime.on_ground = true;
        entity.movement_runtime.colliding = true;
        entity.movement_runtime.null_colliding = true;
        entity.creature = Some(Box::new(CreatureState {
            animator: Animator::new(&json!({}), "/fixture.animation").unwrap(),
            polygon: Arc::from([
                Vec2::new(-0.5, 0.0),
                Vec2::new(0.5, 0.0),
                Vec2::new(0.0, 1.0),
            ]),
            reversed: false,
            type_label: None,
            level: 1.0,
            team_type: 3,
            team: 2,
            damage_on_touch: false,
            aggressive: false,
            death_particle: String::new(),
            physics_forces: Vec::new(),
            physics_force_regions: Vec::new(),
            death_sound: String::new(),
            name: None,
            display_nametag: false,
            chat: (0, String::new(), String::new()),
            interactive: false,
            damage_bar: 0,
            drop_pool: Value::Null,
            active_skill_name: String::new(),
            mouth_offset: Vec2::new(0.0, 0.0),
            animation_parameters: BTreeMap::new(),
            last_wire: None,
            effect_animators: BTreeMap::new(),
            combat: Default::default(),
            npc: None,
        }));
        entity
    }
    #[test]
    fn hit_poly_is_rotated_by_the_actor_rotation_before_translation() {
        // Monster::hitPoly: rotate(mcontroller rotation), then translate(position).
        use crate::combat::geometry::{Poly, v};
        let mut entity = sample_entity();
        entity.creature.as_mut().unwrap().combat.self_damage_poly = Poly::new(vec![v(1.0, 0.0), v(2.0, 0.0), v(2.0, 1.0)]);
        let mut profile = entity.movement.clone();
        let mut defaults = (*profile.movement_defaults).clone();
        defaults.collision_poly = Some(Default::default());
        profile.movement_defaults = std::sync::Arc::new(defaults);
        let actor = entity.movement_runtime.ensure_actor(&profile, [12.5, -0.03125], [0.0, 0.0], 1).unwrap();
        actor.mc.set_rotation(std::f32::consts::FRAC_PI_2);
        let poly = hit_poly(&entity).unwrap();
        let expected = [(12.5, 0.96875), (12.5, 1.96875), (11.5, 1.96875)];
        for (vertex, (x, y)) in poly.vertexes.iter().zip(expected) {
            assert!((vertex.x - x).abs() < 1e-4 && (vertex.y - y).abs() < 1e-4, "{vertex:?} != ({x}, {y})");
        }
    }
    #[test]
    fn complete_monster_initial_state_matches_archived_net_elements() {
        let entity = sample_entity();
        assert_eq!(
            state(&entity).unwrap().full(),
            include_bytes!("../../tests/fixtures/monster-initial-747.bin")
        );
    }
    #[test]
    fn monster_changes_retain_nested_delta_indexes() {
        let mut entity = sample_entity();
        let previous = state(&entity).unwrap();
        entity.creature.as_mut().unwrap().interactive = true;
        assert_eq!(
            state(&entity).unwrap().top_delta(&previous),
            Some(vec![0, 23, 1, 0])
        );
        entity.creature.as_mut().unwrap().interactive = false;
        entity
            .status
            .stats
            .modify_resource("health", -10.0)
            .unwrap();
        assert_eq!(
            state(&entity).unwrap().top_delta(&previous),
            Some(vec![0, 17, 1, 2, 66, 180, 0, 0, 0, 0, 0])
        );
    }
    #[test]
    fn procedural_part_parameter_merges_match_vanilla_rules() {
        let description = json!({
            "sum": ["add", 2],
            "factor": ["multiply", 3],
            "list": ["merge", ["base"]],
            "map": ["merge", {"keep": 1, "replace": 1}],
            "choice": ["override", "default"]
        });
        let first = json!({
            "sum": 4,
            "factor": 2,
            "list": ["a"],
            "map": {"replace": 2},
            "choice": "part"
        });
        let second = json!({
            "sum": 1,
            "list": ["b"],
            "map": {"extra": 3},
            "choice": null
        });
        let merged = merge_part_parameters(&description, &[&first, &second]).unwrap();
        assert_eq!(merged["sum"], json!(7.0));
        assert_eq!(merged["factor"], json!(6.0));
        assert_eq!(merged["list"], json!(["base", "a", "b"]));
        assert_eq!(merged["map"], json!({"keep": 1, "replace": 2, "extra": 3}));
        assert_eq!(merged["choice"], json!("part"));
    }

    #[test]
    fn final_parameter_merge_appends_script_and_skill_lists() {
        let base = json!({
            "scripts": ["/base.lua"],
            "skills": ["base"],
            "nested": {"a": 1, "keep": true}
        });
        let part = json!({
            "scripts": ["/part.lua"],
            "skills": ["part"],
            "nested": {"a": 2}
        });
        assert_eq!(
            merge_final_parameters(&[&base, &part]).unwrap(),
            json!({
                "scripts": ["/base.lua", "/part.lua"],
                "skills": ["base", "part"],
                "nested": {"a": 2, "keep": true}
            })
        );
    }

    #[test]
    fn health_function_clamps_and_interpolates_world_level() {
        let function = json!(["linear", "clamp", [1, 1], [3, 5]]);
        assert_eq!(evaluate_health_function(&function, 0.0).unwrap(), 1.0);
        assert_eq!(evaluate_health_function(&function, 2.0).unwrap(), 3.0);
        assert_eq!(evaluate_health_function(&function, 8.0).unwrap(), 5.0);
        assert!(evaluate_health_function(&json!(["cubic", "clamp", [1, 1]]), 1.0).is_err());
    }
}
