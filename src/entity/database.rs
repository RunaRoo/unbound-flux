use super::{
    ai::{BrainKind, BrainProfile},
    model::{EntityBody, EntityTransform, EntityVitals, ServerEntityClass, ServerEntitySpec},
    movement::ActorMovementProfile,
    plant::PlantDatabase,
    spawn::SpawnTypeDatabase,
    status::{StatusControllerState, StatusEffectDatabase},
};
use crate::{
    assets::{star_json::StarJsonExt, AssetDatabase, AssetReference},
    game::Vec2,
    gameplay_lua::EntityScriptSpec,
    starbound_lua::gameplay::types::ScriptContextKind,
};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::{collections::{BTreeMap, BTreeSet}, sync::Arc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonsterArchetype {
    pub name: Arc<str>,
    pub path: Arc<str>,
    pub short_description: Arc<str>,
    /// `MonsterType::description` (optString).
    pub description: Option<Arc<str>>,
    pub categories: Arc<[String]>,
    pub parts: Arc<[String]>,
    pub animation: Arc<str>,
    pub colors: Arc<str>,
    pub reversed: bool,
    pub drop_pools: Arc<JsonValue>,
    pub base_parameters: Arc<JsonValue>,
    pub part_parameter_description: Arc<JsonValue>,
    pub part_parameter_overrides: Arc<JsonValue>,
    pub scripts: Arc<[String]>,
    pub initial_script_delta: u32,
    pub status: StatusControllerState,
    pub persistent: bool,
    pub keep_alive: bool,
    pub aggressive: bool,
    pub critter: bool,
    pub damage_team_type: Arc<str>,
    pub damage_team: u32,
    pub body: EntityBody,
    pub movement: ActorMovementProfile,
    pub maximum_health: f32,
    pub brain: BrainProfile,
}

#[derive(Debug, Clone)]
pub(super) struct MonsterPartDefinition {
    pub name: Arc<str>,
    pub path: Arc<str>,
    pub frames: Arc<JsonValue>,
    pub parameters: Arc<JsonValue>,
}

#[derive(Debug, Clone)]
pub(super) struct MonsterSkillDefinition {
    /// `MonsterSkill::config` (`skill.getObject("config", {})`).
    pub config: Arc<JsonValue>,
    pub parameters: Arc<JsonValue>,
    pub animation_parameters: Arc<JsonValue>,
}

impl MonsterArchetype {
    pub fn spawn_spec(&self, seed: u64, position: Vec2<f32>) -> ServerEntitySpec {
        self.spawn_spec_with_parameters(seed, position, JsonValue::Object(JsonMap::new()))
    }

    pub fn spawn_spec_with_parameters(
        &self,
        seed: u64,
        position: Vec2<f32>,
        parameters: JsonValue,
    ) -> ServerEntitySpec {
        let kind = if self.critter {
            BrainKind::PassiveCritter
        } else {
            BrainKind::HostileMonster
        };
        let parameters = Arc::new(parameters);
        let script = (!self.scripts.is_empty()).then(|| EntityScriptSpec {
            context: ScriptContextKind::Monster,
            scripts: self.scripts.clone(),
            config: if parameters.as_object().is_some_and(|object| object.is_empty()) {
                self.base_parameters.clone()
            } else {
                Arc::new(merge_json(self.base_parameters.as_ref().clone(), parameters.as_ref().clone()))
            },
            parameters: parameters.clone(),
            initial_update_delta: self.initial_script_delta,
        });
        let unique_id = parameters.get("uniqueId").and_then(JsonValue::as_str).map(str::to_owned);
        ServerEntitySpec {
            class: if self.critter {
                ServerEntityClass::Critter
            } else {
                ServerEntityClass::Monster
            },
            archetype: self.name.clone(),
            parameters,
            seed,
            unique_id,
            transform: EntityTransform {
                position,
                velocity: Vec2::new(0.0, 0.0),
                facing: -1,
            },
            body: self.body,
            movement: self.movement.clone(),
            status: self.status.clone(),
            script,
            vitals: EntityVitals {
                health: self.status.stats.resource("health"),
                maximum_health: self.maximum_health,
                invulnerable: self.status.stats.stat_positive("invulnerable"),
            },
            persistent: self.persistent,
            keep_alive: self.keep_alive,
            activation_radius: self.brain.sight_radius.max(32.0),
            background_tick_interval: 60,
            brain: super::ai::EntityBrain::new(kind, position, self.brain),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NpcArchetype {
    pub name: Arc<str>,
    pub path: Arc<str>,
    pub scripts: Arc<[String]>,
    pub script_config: Arc<JsonValue>,
    pub initial_script_delta: u32,
    /// Fully resolved `.npctype` configuration used to construct the exact
    /// protocol-747 NpcVariant store without re-reading or guessing assets.
    pub configuration: Arc<JsonValue>,
    pub status: StatusControllerState,
    pub persistent: bool,
    pub keep_alive: bool,
    pub aggressive: bool,
    pub damage_team_type: Arc<str>,
    pub damage_team: u32,
    pub drop_pools: Arc<[String]>,
    pub body: EntityBody,
    pub movement: ActorMovementProfile,
    pub maximum_health: f32,
    pub brain: BrainProfile,
}

impl NpcArchetype {
    pub fn spawn_spec(&self, seed: u64, position: Vec2<f32>) -> ServerEntitySpec {
        self.spawn_spec_with_parameters(seed, position, JsonValue::Object(JsonMap::new()))
    }

    pub fn spawn_spec_with_parameters(
        &self,
        seed: u64,
        position: Vec2<f32>,
        parameters: JsonValue,
    ) -> ServerEntitySpec {
        let kind = if self.aggressive {
            BrainKind::HostileNpc
        } else {
            BrainKind::Villager
        };
        let parameters = Arc::new(parameters);
        let script = (!self.scripts.is_empty()).then(|| EntityScriptSpec {
            context: ScriptContextKind::Npc,
            scripts: self.scripts.clone(),
            config: self.script_config.clone(),
            parameters: parameters.clone(),
            initial_update_delta: self.initial_script_delta,
        });
        let unique_id = parameters.get("uniqueId").and_then(JsonValue::as_str).map(str::to_owned);
        ServerEntitySpec {
            class: ServerEntityClass::Npc,
            archetype: self.name.clone(),
            parameters,
            seed,
            unique_id,
            transform: EntityTransform {
                position,
                velocity: Vec2::new(0.0, 0.0),
                facing: -1,
            },
            body: self.body,
            movement: self.movement.clone(),
            status: self.status.clone(),
            script,
            vitals: EntityVitals {
                health: self.status.stats.resource("health"),
                maximum_health: self.maximum_health,
                invulnerable: self.status.stats.stat_positive("invulnerable"),
            },
            persistent: self.persistent,
            keep_alive: self.keep_alive,
            activation_radius: self.brain.sight_radius.max(32.0),
            background_tick_interval: 60,
            brain: super::ai::EntityBrain::new(kind, position, self.brain),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityDatabaseReport {
    pub monster_types: usize,
    pub npc_types: usize,
    pub grass_types: usize,
    pub bush_types: usize,
    pub tree_stem_types: usize,
    pub tree_foliage_types: usize,
    pub rejected_monsters: usize,
    pub rejected_npcs: usize,
    pub rejected_plants: usize,
    pub monster_parts: usize,
    pub monster_skills: usize,
    pub monster_color_sets: usize,
    pub named_functions: usize,
    pub spawn_types: usize,
    pub rejected_spawn_types: usize,
    pub status_effects: usize,
    pub rejected_status_effects: usize,
}

#[derive(Clone)]
pub struct EntityDatabases {
    monsters: Arc<BTreeMap<Arc<str>, MonsterArchetype>>,
    npcs: Arc<BTreeMap<Arc<str>, NpcArchetype>>,
    monster_parts: Arc<BTreeMap<String, BTreeMap<String, BTreeMap<String, MonsterPartDefinition>>>>,
    monster_skills: Arc<BTreeMap<String, MonsterSkillDefinition>>,
    monster_colors: Arc<BTreeMap<String, Arc<[JsonValue]>>>,
    named_functions: Arc<BTreeMap<String, Arc<JsonValue>>>,
    default_actor_movement: Arc<JsonValue>,
    default_movement: Arc<JsonValue>,
    /// DamageDatabase: damage kind -> elemental type resistance stat.
    damage_resistance_stats: Arc<BTreeMap<String, String>>,
    plants: Arc<PlantDatabase>,
    spawn_types: Arc<SpawnTypeDatabase>,
    status_effects: Arc<StatusEffectDatabase>,
    /// StagehandDatabase: `.stagehand` type name -> config.
    stagehands: Arc<BTreeMap<String, Arc<JsonValue>>>,
    /// Inert actor body for stagehands (they have no movement controller).
    stagehand_body: (EntityBody, ActorMovementProfile),
    /// VehicleDatabase: `.vehicle` name -> (asset path, config).
    vehicles: Arc<BTreeMap<String, (String, Arc<JsonValue>)>>,
    report: EntityDatabaseReport,
}

impl EntityDatabases {
    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let default_actor_movement = assets
            .read_json("/default_actor_movement.config")
            .context("resolve /default_actor_movement.config for actor movement defaults")?;
        let default_movement = assets
            .read_json("/default_movement.config")
            .context("resolve /default_movement.config for MovementController defaults")?;
        let damage_resistance_stats = compile_damage_resistance_stats(assets)
            .context("compile DamageDatabase (/damage/elementaltypes.config, .damage)")?;
        let mut report = EntityDatabaseReport::default();
        let plants = PlantDatabase::compile(assets).context("compile asset-driven Plant database")?;
        let spawn_types = SpawnTypeDatabase::compile(assets)
            .context("compile asset-driven .spawntypes database")?;
        let status_effects = StatusEffectDatabase::compile(assets)
            .context("compile asset-driven .statuseffect database")?;
        let plant_report = plants.report();
        let spawn_report = spawn_types.report();
        let status_report = status_effects.report();
        report.grass_types = plant_report.grass_types;
        report.bush_types = plant_report.bush_types;
        report.tree_stem_types = plant_report.tree_stem_types;
        report.tree_foliage_types = plant_report.tree_foliage_types;
        report.rejected_plants = plant_report.rejected_definitions;
        report.spawn_types = spawn_report.spawn_types;
        report.rejected_spawn_types = spawn_report.rejected_spawn_types;
        report.status_effects = status_report.effects;
        report.rejected_status_effects = status_report.rejected_effects;

        // MonsterDatabase owns immutable part, skill and palette registries.
        // Compile them once at Root startup so spawning a creature never scans
        // the global asset index or reparses every .monsterpart/.monsterskill.
        let monster_parts = compile_monster_parts(assets).context("compile .monsterpart directory")?;
        let monster_skills = compile_monster_skills(assets).context("compile .monsterskill directory")?;
        let monster_colors = compile_monster_colors(assets).context("compile .monstercolors directory")?;
        let named_functions = compile_named_functions(assets).context("compile .functions database")?;
        report.monster_parts = monster_parts
            .values()
            .flat_map(|types| types.values())
            .map(|parts| parts.len())
            .sum();
        report.monster_skills = monster_skills.len();
        report.monster_color_sets = monster_colors.len();
        report.named_functions = named_functions.len();

        let mut monsters = BTreeMap::new();
        for path in assets.scan_suffix(".monstertype") {
            match compile_monster(assets, &path, default_actor_movement.as_ref(), default_movement.as_ref()) {
                Ok(definition) => {
                    let key: Arc<str> = Arc::from(definition.name.to_ascii_lowercase());
                    if let Some(previous) = monsters.insert(key, definition) {
                        bail!("monster type '{}' is defined by both '{}' and '{}'", previous.name, previous.path, path);
                    }
                }
                Err(error) => {
                    report.rejected_monsters = report.rejected_monsters.saturating_add(1);
                    tracing::warn!(asset = %path, error = %format!("{error:#}"), "monster archetype rejected");
                }
            }
        }
        report.monster_types = monsters.len();

        // Vanilla NpcDatabase::buildConfig recursively resolves `baseType` before
        // the configuration is used by either entity construction or root.npcConfig.
        // Build a raw name -> asset map first so inheritance can be resolved across
        // arbitrary asset ordering without re-reading files for every NPC.
        let mut npc_sources: BTreeMap<String, (String, Arc<JsonValue>)> = BTreeMap::new();
        for path in assets.scan_suffix(".npctype") {
            match assets.read_json(&path).with_context(|| format!("read NPC type '{path}'")) {
                Ok(config) => {
                    let name = required_string(config.as_ref(), "type", &path)
                        .or_else(|_| required_string(config.as_ref(), "npcType", &path));
                    match name {
                        Ok(name) => {
                            let key = name.to_ascii_lowercase();
                            if let Some((previous_path, _)) = npc_sources.get(&key) {
                                bail!("NPC type '{}' is defined by both '{}' and '{}'", name, previous_path, path);
                            }
                            npc_sources.insert(key, (path, config));
                        }
                        Err(error) => {
                            report.rejected_npcs = report.rejected_npcs.saturating_add(1);
                            tracing::warn!(asset = %path, error = %format!("{error:#}"), "NPC archetype rejected");
                        }
                    }
                }
                Err(error) => {
                    report.rejected_npcs = report.rejected_npcs.saturating_add(1);
                    tracing::warn!(asset = %path, error = %format!("{error:#}"), "NPC archetype rejected");
                }
            }
        }

        let mut npcs: BTreeMap<Arc<str>, NpcArchetype> = BTreeMap::new();
        let mut resolved_npcs = BTreeMap::new();
        for key in npc_sources.keys().cloned().collect::<Vec<_>>() {
            let path = npc_sources.get(&key).map(|(path, _)| path.clone()).unwrap_or_default();
            let mut visiting = BTreeSet::new();
            match resolve_npc_config(&key, &npc_sources, &mut resolved_npcs, &mut visiting)
                .and_then(|config| compile_npc(&path, config.as_ref(), default_actor_movement.as_ref(), default_movement.as_ref()))
            {
                Ok(definition) => {
                    npcs.insert(Arc::<str>::from(key), definition);
                }
                Err(error) => {
                    report.rejected_npcs = report.rejected_npcs.saturating_add(1);
                    tracing::warn!(asset = %path, error = %format!("{error:#}"), "NPC archetype rejected");
                }
            }
        }
        report.npc_types = npcs.len();
        if monsters.is_empty() {
            bail!("resolved assets contain no usable .monstertype definitions");
        }
        if npcs.is_empty() {
            bail!("resolved assets contain no usable .npctype definitions");
        }
        // StagehandDatabase::StagehandDatabase.
        let mut stagehands = BTreeMap::new();
        for path in assets.scan_suffix(".stagehand") {
            let config = assets.read_json(&path).with_context(|| format!("Error loading stagehand type '{path}'"))?;
            let name = required_string(config.as_ref(), "type", &path)?;
            if stagehands.insert(name.clone(), config).is_some() {
                bail!("Repeat stagehand type name '{name}'");
            }
        }
        let stagehand_body = compile_actor_movement(default_actor_movement.as_ref(), &JsonValue::Object(JsonMap::new()), default_movement.as_ref())?;
        // VehicleDatabase::VehicleDatabase.
        let mut vehicles = BTreeMap::new();
        for path in assets.scan_suffix(".vehicle") {
            let config = assets.read_json(&path).with_context(|| format!("Error loading vehicle '{path}'"))?;
            let name = required_string(config.as_ref(), "name", &path)?;
            if vehicles.insert(name.clone(), (path.clone(), config)).is_some() {
                bail!("Repeat vehicle name '{name}'");
            }
        }
        Ok(Self {
            vehicles: Arc::new(vehicles),
            stagehands: Arc::new(stagehands),
            stagehand_body,
            monsters: Arc::new(monsters),
            npcs: Arc::new(npcs),
            monster_parts: Arc::new(monster_parts),
            monster_skills: Arc::new(monster_skills),
            monster_colors: Arc::new(monster_colors),
            named_functions: Arc::new(named_functions),
            default_actor_movement,
            default_movement,
            damage_resistance_stats: Arc::new(damage_resistance_stats),
            plants: Arc::new(plants),
            spawn_types: Arc::new(spawn_types),
            status_effects: Arc::new(status_effects),
            report,
        })
    }

    pub fn report(&self) -> EntityDatabaseReport { self.report }
    /// `root.elementalResistance`: DamageDatabase::damageKind (empty -> "default",
    /// lowercased) -> elementalType(...).resistanceStat.
    pub fn elemental_resistance(&self, kind: &str) -> Result<&str> {
        let kind = if kind.is_empty() { "default".to_owned() } else { kind.to_lowercase() };
        self.damage_resistance_stats.get(&kind).map(String::as_str)
            .with_context(|| format!("Unknown damage definition with kind '{kind}'."))
    }
    pub fn plants(&self) -> &PlantDatabase { self.plants.as_ref() }
    pub fn plants_arc(&self) -> Arc<PlantDatabase> { Arc::clone(&self.plants) }
    pub fn spawn_types(&self) -> &SpawnTypeDatabase { self.spawn_types.as_ref() }
    pub fn status_effects(&self) -> &StatusEffectDatabase { self.status_effects.as_ref() }
    pub fn status_effects_arc(&self) -> Arc<StatusEffectDatabase> { Arc::clone(&self.status_effects) }
    pub fn monster(&self, name: &str) -> Option<&MonsterArchetype> {
        self.monsters.get(name.trim().to_ascii_lowercase().as_str())
    }
    /// StagehandDatabase::createStagehand: jsonMerge(type config, extraConfig).
    pub fn stagehand_config(&self, type_name: &str, extra: &JsonValue) -> Option<JsonValue> {
        let base = self.stagehands.get(type_name)?;
        Some(if extra.is_object() { merge_json(base.as_ref().clone(), extra.clone()) } else { base.as_ref().clone() })
    }
    pub fn stagehand_body(&self) -> &(EntityBody, ActorMovementProfile) { &self.stagehand_body }
    /// VehicleDatabase: (asset path, base config) of a vehicle.
    pub fn vehicle(&self, name: &str) -> Option<(&str, &Arc<JsonValue>)> {
        self.vehicles.get(name).map(|(path, config)| (path.as_str(), config))
    }
    pub fn npc(&self, name: &str) -> Option<&NpcArchetype> {
        self.npcs.get(name.trim().to_ascii_lowercase().as_str())
    }
    pub(super) fn monster_part_choices(
        &self,
        category: &str,
        part_type: &str,
    ) -> Option<&BTreeMap<String, MonsterPartDefinition>> {
        self.monster_parts.get(category)?.get(part_type)
    }
    /// `MonsterDatabase::skillConfigParameter`.
    pub fn monster_skill_config_parameter(&self, skill: &str, parameter: &str) -> JsonValue {
        self.monster_skills
            .get(skill)
            .and_then(|s| s.config.get(parameter).cloned())
            .unwrap_or(JsonValue::Null)
    }
    pub(super) fn monster_skill(&self, name: &str) -> Option<&MonsterSkillDefinition> {
        self.monster_skills.get(name)
    }
    pub(super) fn monster_color_choices(&self, name: &str) -> Option<&[JsonValue]> {
        self.monster_colors.get(name).map(|value| value.as_ref())
    }
    pub(crate) fn named_function(&self, name: &str) -> Option<&JsonValue> {
        self.named_functions.get(name).map(|value| value.as_ref())
    }
    pub fn default_actor_movement(&self) -> &JsonValue {
        self.default_actor_movement.as_ref()
    }
    pub fn default_movement(&self) -> &JsonValue {
        self.default_movement.as_ref()
    }
    pub fn monster_names(&self) -> impl Iterator<Item = &str> {
        self.monsters.values().map(|definition| definition.name.as_ref())
    }
    pub fn stagehand_names(&self) -> impl Iterator<Item = &str> {
        self.stagehands.keys().map(String::as_str)
    }
    pub fn npc_names(&self) -> impl Iterator<Item = &str> {
        self.npcs.values().map(|definition| definition.name.as_ref())
    }
}

fn compile_monster_parts(
    assets: &AssetDatabase,
) -> Result<BTreeMap<String, BTreeMap<String, BTreeMap<String, MonsterPartDefinition>>>> {
    let mut directory: BTreeMap<String, BTreeMap<String, BTreeMap<String, MonsterPartDefinition>>> = BTreeMap::new();
    for path in assets.scan_suffix(".monsterpart") {
        let config = assets.read_json(&path).with_context(|| format!("read monster part '{path}'"))?;
        if config.is_null() { continue; }
        let name = required_string(config.as_ref(), "name", &path)?;
        let category = required_string(config.as_ref(), "category", &path)?;
        let part_type = required_string(config.as_ref(), "type", &path)?;
        let frames = config.get("frames")
            .and_then(JsonValue::as_object)
            .with_context(|| format!("{path}.frames must be an object"))?;
        let parameters = config.get("parameters").cloned().unwrap_or_else(empty_object);
        if !parameters.is_object() {
            bail!("{path}.parameters must be an object");
        }
        let part = MonsterPartDefinition {
            name: Arc::from(name.as_str()),
            path: Arc::from(path.as_str()),
            frames: Arc::new(JsonValue::Object(frames.clone())),
            parameters: Arc::new(parameters),
        };
        let names = directory.entry(category.clone()).or_default().entry(part_type.clone()).or_default();
        if names.insert(name.clone(), part).is_some() {
            bail!("repeat monster part name '{name}' for category '{category}' type '{part_type}'");
        }
    }
    Ok(directory)
}

fn compile_damage_resistance_stats(assets: &AssetDatabase) -> Result<BTreeMap<String, String>> {
    // Minimal test asset sets carry no DamageDatabase.
    if !assets.asset_exists("/damage/elementaltypes.config") { return Ok(BTreeMap::new()); }
    let elemental = assets.read_json("/damage/elementaltypes.config")?;
    let mut stats = BTreeMap::new();
    for (name, value) in elemental.as_object().context("elementaltypes.config must be an object")? {
        let stat = value.get("resistanceStat").and_then(JsonValue::as_str)
            .with_context(|| format!("elemental type '{name}' requires resistanceStat"))?;
        stats.insert(name.clone(), stat.to_owned());
    }
    let mut kinds = BTreeMap::new();
    for path in assets.scan_suffix(".damage") {
        let config = assets.read_json(&path).with_context(|| format!("read damage kind '{path}'"))?;
        if config.is_null() { continue; }
        let name = required_string(config.as_ref(), "kind", &path)?;
        let elemental_type = config.get("elementalType").and_then(JsonValue::as_str).unwrap_or("default");
        let stat = stats.get(elemental_type)
            .with_context(|| format!("Undefined elemental type {elemental_type} in damage kind {name}"))?;
        if kinds.insert(name.clone(), stat.clone()).is_some() {
            bail!("Duplicate damage kind Name {name}. configfile {path}");
        }
    }
    Ok(kinds)
}

fn compile_monster_skills(assets: &AssetDatabase) -> Result<BTreeMap<String, MonsterSkillDefinition>> {
    let mut skills = BTreeMap::new();
    for path in assets.scan_suffix(".monsterskill") {
        let config = assets.read_json(&path).with_context(|| format!("read monster skill '{path}'"))?;
        if config.is_null() { continue; }
        let name = required_string(config.as_ref(), "name", &path)?;
        let parameters = config.get("parameters").cloned().unwrap_or_else(empty_object);
        let animation_parameters = config.get("animationParameters").cloned().unwrap_or_else(empty_object);
        if !parameters.is_object() {
            bail!("{path}.parameters must be an object");
        }
        if !animation_parameters.is_object() {
            bail!("{path}.animationParameters must be an object");
        }
        let skill_config = config.get("config").cloned().unwrap_or_else(empty_object);
        if !skill_config.is_object() {
            bail!("{path}.config must be an object");
        }
        let definition = MonsterSkillDefinition {
            config: Arc::new(skill_config),
            parameters: Arc::new(parameters),
            animation_parameters: Arc::new(animation_parameters),
        };
        if skills.insert(name.clone(), definition).is_some() {
            bail!("repeat monster skill name '{name}' from '{path}'");
        }
    }
    Ok(skills)
}

fn compile_monster_colors(assets: &AssetDatabase) -> Result<BTreeMap<String, Arc<[JsonValue]>>> {
    let mut colors = BTreeMap::new();
    for path in assets.scan_suffix(".monstercolors") {
        let config = assets.read_json(&path).with_context(|| format!("read monster colors '{path}'"))?;
        if config.is_null() { continue; }
        let name = required_string(config.as_ref(), "name", &path)?;
        let swaps = config.get("swaps")
            .and_then(JsonValue::as_array)
            .with_context(|| format!("{path}.swaps must be an array"))?;
        if swaps.is_empty() {
            bail!("{path}.swaps cannot be empty");
        }
        for (index, swap) in swaps.iter().enumerate() {
            if !swap.is_object() {
                bail!("{path}.swaps[{index}] must be an object");
            }
        }
        if colors.insert(name.clone(), Arc::<[JsonValue]>::from(swaps.clone())).is_some() {
            bail!("duplicate monster colors name '{name}' from '{path}'");
        }
    }
    Ok(colors)
}

fn compile_named_functions(assets: &AssetDatabase) -> Result<BTreeMap<String, Arc<JsonValue>>> {
    let mut functions = BTreeMap::new();
    for path in assets.scan_suffix(".functions") {
        let config = assets.read_json(&path).with_context(|| format!("read function database '{path}'"))?;
        let object = config.as_object().with_context(|| format!("{path} must be an object"))?;
        for (name, function) in object {
            if functions.insert(name.clone(), Arc::new(function.clone())).is_some() {
                bail!("named Function '{name}' defined twice, second time from {path}");
            }
        }
    }
    Ok(functions)
}

fn validate_part_parameter_description(description: &JsonValue, path: &str) -> Result<()> {
    let object = description.as_object().with_context(|| format!("{path}.partParameterDescription must be an object"))?;
    for (name, descriptor) in object {
        let descriptor = descriptor.as_array().with_context(|| format!("{path}.partParameterDescription.{name} must be an array"))?;
        if descriptor.len() < 2 {
            bail!("{path}.partParameterDescription.{name} requires [mergeMethod, default]");
        }
        descriptor[0].as_str().with_context(|| format!("{path}.partParameterDescription.{name}[0] must be a string"))?;
    }
    Ok(())
}

fn compile_monster(
    assets: &AssetDatabase,
    path: &str,
    default_actor_movement: &JsonValue,
    default_movement: &JsonValue,
) -> Result<MonsterArchetype> {
    let config = assets.read_json(path).with_context(|| format!("read monster type '{path}'"))?;
    let name = required_string(config.as_ref(), "type", path)?;
    let base = config.get("baseParameters").cloned().unwrap_or_else(empty_object);
    let movement = super::movement::merge_actor_movement_parameters(
        default_actor_movement,
        base.get("movementSettings").unwrap_or(&JsonValue::Null),
    )?;
    let (body, movement) = compile_actor_movement(&movement, &base, default_movement)?;
    let categories = string_array(config.get("categories"), &format!("{path}.categories"))?;
    let parts = string_array(config.get("parts"), &format!("{path}.parts"))?;
    let animation = required_string(config.as_ref(), "animation", path)?;
    let colors = config.get("colors").and_then(JsonValue::as_str).unwrap_or("default").trim();
    if colors.is_empty() { bail!("{path}.colors cannot be empty"); }
    let reversed = config.get("reversed").and_then(JsonValue::as_bool).unwrap_or(false);
    let (part_parameter_description, part_parameter_overrides) = if let Some(part_parameters) = config.get("partParameters").and_then(JsonValue::as_str) {
        let part_path = AssetReference::relative_to(path, part_parameters)?.join();
        let part_config = assets.read_json(&part_path)
            .with_context(|| format!("read monster part parameter source '{part_path}'"))?;
        let description = part_config.get("partParameterDescription")
            .and_then(JsonValue::as_object)
            .with_context(|| format!("{part_path}.partParameterDescription must be an object"))?;
        let overrides = part_config.get("partParameters")
            .and_then(JsonValue::as_object)
            .with_context(|| format!("{part_path}.partParameters must be an object"))?;
        (JsonValue::Object(description.clone()), JsonValue::Object(overrides.clone()))
    } else {
        let description = config.get("partParameterDescription")
            .cloned()
            .unwrap_or_else(empty_object);
        if !description.is_object() {
            bail!("{path}.partParameterDescription must be an object");
        }
        (description, empty_object())
    };
    validate_part_parameter_description(&part_parameter_description, path)?;
    let scripts = string_array(base.get("scripts"), &format!("{path}.baseParameters.scripts"))?;
    let initial_script_delta = u32_value(base.get("initialScriptDelta"), 5, &format!("{path}.baseParameters.initialScriptDelta"))?;
    let status_config = base.get("statusSettings")
        .with_context(|| format!("{path}.baseParameters.statusSettings is required for native actor status"))?;
    let status = StatusControllerState::from_config(status_config)
        .with_context(|| format!("compile {path}.baseParameters.statusSettings"))?;
    // Vanilla StatSet: a missing `health` resource reads as 0, so such an
    // entity (e.g. a spawner monster) counts as dead at once; it is not
    // rejected.
    let maximum_health = health_maximum(&status);
    if !maximum_health.is_finite() || maximum_health < 0.0 {
        bail!("{path} statusSettings.health maximum must be finite and not negative");
    }
    let critter = categories.iter().any(|category| category.eq_ignore_ascii_case("critter"))
        || scripts.iter().any(|script| script.to_ascii_lowercase().contains("critter"))
        || base.get("damageTeamType").and_then(JsonValue::as_str) == Some("passive");
    let aggressive = base.get("aggressive").and_then(JsonValue::as_bool)
        .unwrap_or(!critter && base.get("damageTeamType").and_then(JsonValue::as_str).unwrap_or("enemy") == "enemy");
    let sight_radius = brain_f32(base.get("targetRadius").or_else(|| base.get("sightRadius")), 28.0, &format!("{path}.baseParameters.targetRadius"))?;
    let attack_range = brain_f32(base.get("attackRange"), 1.75, &format!("{path}.baseParameters.attackRange"))?;
    Ok(MonsterArchetype {
        name: Arc::from(name),
        path: Arc::from(path),
        short_description: Arc::from(config.get("shortdescription").and_then(JsonValue::as_str).unwrap_or("")),
        description: config.get("description").and_then(JsonValue::as_str).map(Arc::from),
        categories: categories.into(),
        parts: parts.into(),
        animation: Arc::from(animation),
        colors: Arc::from(colors),
        reversed,
        drop_pools: Arc::new(config.get("dropPools").cloned().or_else(|| base.get("dropPools").cloned()).unwrap_or(JsonValue::Null)),
        base_parameters: Arc::new(base.clone()),
        part_parameter_description: Arc::new(part_parameter_description),
        part_parameter_overrides: Arc::new(part_parameter_overrides),
        scripts: scripts.into(),
        initial_script_delta,
        status,
        persistent: base.get("persistent").and_then(JsonValue::as_bool).unwrap_or(false),
        keep_alive: base.get("keepAlive").and_then(JsonValue::as_bool).unwrap_or(false),
        aggressive,
        critter,
        damage_team_type: Arc::from(base.get("damageTeamType").and_then(JsonValue::as_str).unwrap_or(if critter { "passive" } else { "enemy" })),
        damage_team: u32_value(base.get("damageTeam"), if critter { 0 } else { 2 }, &format!("{path}.baseParameters.damageTeam"))?,
        body,
        movement,
        maximum_health,
        brain: BrainProfile {
            sight_radius,
            hearing_radius: positive_f32(base.get("hearingRadius"), 8.0, &format!("{path}.baseParameters.hearingRadius"))?,
            attack_range,
            forget_after_steps: seconds_to_steps(base.get("damageReceivedAggressiveDuration"), 3.0, &format!("{path}.baseParameters.damageReceivedAggressiveDuration"))?,
            path_refresh_steps: 15,
            wander_change_steps: 120,
        },
    })
}

fn resolve_npc_config(
    name: &str,
    sources: &BTreeMap<String, (String, Arc<JsonValue>)>,
    cache: &mut BTreeMap<String, Arc<JsonValue>>,
    visiting: &mut BTreeSet<String>,
) -> Result<Arc<JsonValue>> {
    let key = name.trim().to_ascii_lowercase();
    if let Some(config) = cache.get(&key) {
        return Ok(Arc::clone(config));
    }
    if !visiting.insert(key.clone()) {
        bail!("cyclic NPC baseType inheritance involving '{name}'");
    }

    let (path, raw) = sources
        .get(&key)
        .with_context(|| format!("unknown NPC baseType '{name}'"))?;
    let base_type = raw
        .get("baseType")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();

    let resolved = if base_type.is_empty() {
        raw.as_ref().clone()
    } else {
        let parent = resolve_npc_config(base_type, sources, cache, visiting)
            .with_context(|| format!("resolve baseType '{base_type}' for '{path}'"))?;
        merge_npc_config_values(parent.as_ref().clone(), raw.as_ref().clone())
    };

    visiting.remove(&key);
    let resolved = Arc::new(resolved);
    cache.insert(key, Arc::clone(&resolved));
    Ok(resolved)
}

/// Exact shape of Vanilla `mergeConfigValues`: objects merge recursively,
/// a null merger preserves the base value, and every other merger replaces it.
pub(crate) fn merge_npc_config_values(base: JsonValue, merger: JsonValue) -> JsonValue {
    if merger.is_null() {
        return base;
    }
    match (base, merger) {
        (JsonValue::Object(mut base), JsonValue::Object(merger)) => {
            for (key, value) in merger {
                let merged = match base.remove(&key) {
                    Some(existing) => merge_npc_config_values(existing, value),
                    None => value,
                };
                base.insert(key, merged);
            }
            JsonValue::Object(base)
        }
        (_, merger) => merger,
    }
}

fn compile_npc(
    path: &str,
    config: &JsonValue,
    default_actor_movement: &JsonValue,
    default_movement: &JsonValue,
) -> Result<NpcArchetype> {
    let name = required_string(config, "type", path)
        .or_else(|_| required_string(config, "npcType", path))?;
    let movement = super::movement::merge_actor_movement_parameters(
        default_actor_movement,
        config.get("movementParameters").unwrap_or(&JsonValue::Null),
    )?;
    let (body, movement) = compile_actor_movement(&movement, config, default_movement)?;
    let damage_team_type = config.get("damageTeamType").and_then(JsonValue::as_str).unwrap_or("friendly");
    let aggressive = config.get("aggressive").and_then(JsonValue::as_bool)
        .unwrap_or(damage_team_type == "enemy");
    let status_config = config.get("statusControllerSettings")
        .with_context(|| format!("{path}.statusControllerSettings is required for native actor status"))?;
    let status = StatusControllerState::from_config(status_config)
        .with_context(|| format!("compile {path}.statusControllerSettings"))?;
    // Vanilla StatSet: a missing `health` resource reads as 0, so such an
    // entity (e.g. a spawner monster) counts as dead at once; it is not
    // rejected.
    let maximum_health = health_maximum(&status);
    if !maximum_health.is_finite() || maximum_health < 0.0 {
        bail!("{path} statusControllerSettings.health maximum must be finite and not negative");
    }
    Ok(NpcArchetype {
        name: Arc::from(name),
        path: Arc::from(path),
        scripts: string_array(config.get("scripts"), &format!("{path}.scripts"))?.into(),
        script_config: Arc::new(config.get("scriptConfig").cloned().unwrap_or_else(empty_object)),
        initial_script_delta: u32_value(config.get("initialScriptDelta"), 5, &format!("{path}.initialScriptDelta"))?,
        configuration: Arc::new(config.clone()),
        status,
        persistent: config.get("persistent").and_then(JsonValue::as_bool).unwrap_or(false),
        keep_alive: config.get("keepAlive").and_then(JsonValue::as_bool).unwrap_or(false),
        aggressive,
        damage_team_type: Arc::from(damage_team_type),
        damage_team: u32_value(config.get("damageTeam"), if aggressive { 2 } else { 0 }, &format!("{path}.damageTeam"))?,
        drop_pools: string_array(config.get("dropPools"), &format!("{path}.dropPools"))?.into(),
        body,
        movement,
        maximum_health,
        brain: BrainProfile {
            sight_radius: brain_f32(config.get("targetRadius").or_else(|| config.get("sightRadius")), 24.0, &format!("{path}.targetRadius"))?,
            hearing_radius: brain_f32(config.get("hearingRadius"), 8.0, &format!("{path}.hearingRadius"))?,
            attack_range: brain_f32(config.get("attackRange"), 1.75, &format!("{path}.attackRange"))?,
            forget_after_steps: 180,
            path_refresh_steps: 20,
            wander_change_steps: 180,
        },
    })
}

pub(super) fn compile_actor_movement(
    movement: &JsonValue,
    parameters: &JsonValue,
    default_movement: &JsonValue,
) -> Result<(EntityBody, ActorMovementProfile)> {
    let mut profile = ActorMovementProfile::from_merged_configs(movement, default_movement)?;
    // These identity defaults are part of Vanilla MonsterVariant semantics,
    // not Flux physics tuning. All physical values themselves come from the
    // merged actor-movement asset.
    let walk_multiplier = non_negative_f32(parameters.get("walkMultiplier"), 1.0, "walkMultiplier")?;
    let run_multiplier = non_negative_f32(parameters.get("runMultiplier"), 1.0, "runMultiplier")?;
    let jump_multiplier = non_negative_f32(parameters.get("jumpMultiplier"), 1.0, "jumpMultiplier")?;
    profile.walk_speed *= walk_multiplier;
    profile.run_speed *= run_multiplier;
    profile.jump_speed *= jump_multiplier;
    // Store the effective values too: a temporary Lua physics override must
    // not silently discard variant movement multipliers when it recompiles.
    let effective = Arc::make_mut(&mut profile.parameters);
    effective["walkSpeed"] = serde_json::json!(profile.walk_speed);
    effective["runSpeed"] = serde_json::json!(profile.run_speed);
    effective["airJumpProfile"]["jumpSpeed"] = serde_json::json!(profile.jump_speed);
    // Same effective values for the Vanilla ActorMovementController.
    let actor = Arc::make_mut(&mut profile.actor);
    actor.walk_speed = Some(profile.walk_speed);
    actor.run_speed = Some(profile.run_speed);
    actor.air_jump_profile.jump_speed = Some(profile.jump_speed);

    let [min_x, min_y, max_x, max_y] = profile.collision_bounds;
    let body = EntityBody {
        half_width: ((max_x - min_x) * 0.5).max(f32::EPSILON),
        height: (max_y - min_y).max(f32::EPSILON),
        mass: profile.movement.mass,
        gravity_multiplier: profile.movement.gravity_multiplier,
        walk_speed: profile.walk_speed,
        run_speed: profile.run_speed,
        jump_speed: profile.jump_speed,
    };
    Ok((body, profile))
}

fn polygon_bounds(value: &JsonValue) -> Option<(f32, f32, f32, f32)> {
    let points = value.as_array()?;
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for point in points {
        let pair = point.as_array()?;
        let x = pair.first()?.star_f32().ok()?;
        let y = pair.get(1)?.star_f32().ok()?;
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    (min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite())
        .then_some((min_x, min_y, max_x, max_y))
}

fn required_string(value: &JsonValue, key: &str, path: &str) -> Result<String> {
    let text = value.get(key).and_then(JsonValue::as_str)
        .with_context(|| format!("{path}.{key} must be a string"))?.trim();
    if text.is_empty() { bail!("{path}.{key} cannot be empty"); }
    Ok(text.to_owned())
}

fn string_array(value: Option<&JsonValue>, path: &str) -> Result<Vec<String>> {
    let Some(value) = value else { return Ok(Vec::new()); };
    if value.is_null() { return Ok(Vec::new()); }
    value.as_array().with_context(|| format!("{path} must be an array"))?
        .iter().enumerate().map(|(index, value)| {
            let text = value.as_str().with_context(|| format!("{path}[{index}] must be a string"))?.trim();
            if text.is_empty() { bail!("{path}[{index}] cannot be empty"); }
            Ok(text.to_owned())
        }).collect()
}

fn numeric_f32(value: Option<&JsonValue>, default: f32, path: &str) -> Result<f32> {
    match value {
        None | Some(JsonValue::Null) => Ok(default),
        Some(value) => value
            .star_f32()
            .with_context(|| format!("{path} must be numeric")),
    }
}

/// Flux native-brain tuning (not a Vanilla field): Vanilla configs may use
/// other shapes (e.g. `attackRange: [min, max]` for behaviour scripts), so a
/// non-numeric value falls back to the default instead of rejecting the
/// monster.
fn brain_f32(value: Option<&JsonValue>, default: f32, _path: &str) -> Result<f32> {
    Ok(value.and_then(JsonValue::as_f64).map(|v| v as f32).filter(|v| v.is_finite() && *v > 0.0).unwrap_or(default))
}

fn positive_f32(value: Option<&JsonValue>, default: f32, path: &str) -> Result<f32> {
    let value = numeric_f32(value, default, path)?;
    if !value.is_finite() || value <= 0.0 { bail!("{path} must be finite and positive"); }
    Ok(value)
}

fn non_negative_f32(value: Option<&JsonValue>, default: f32, path: &str) -> Result<f32> {
    let value = numeric_f32(value, default, path)?;
    if !value.is_finite() || value < 0.0 { bail!("{path} must be finite and non-negative"); }
    Ok(value)
}

fn u32_value(value: Option<&JsonValue>, default: u32, path: &str) -> Result<u32> {
    match value {
        None | Some(JsonValue::Null) => Ok(default),
        Some(value) => value
            .star_u32()
            .with_context(|| format!("{path} must use Vanilla-compatible unsigned numeric semantics")),
    }
}

fn seconds_to_steps(value: Option<&JsonValue>, default: f32, path: &str) -> Result<u64> {
    let seconds = positive_f32(value, default, path)?;
    Ok((seconds * 60.0).round().max(1.0) as u64)
}

fn empty_object() -> JsonValue { JsonValue::Object(JsonMap::new()) }

fn merge_json(base: JsonValue, overlay: JsonValue) -> JsonValue {
    if overlay.is_null() { return base; }
    match (base, overlay) {
        (JsonValue::Object(mut base), JsonValue::Object(overlay)) => {
            for (key, value) in overlay {
                let merged = match base.remove(&key) {
                    Some(existing) => merge_json(existing, value),
                    None => value,
                };
                base.insert(key, merged);
            }
            JsonValue::Object(base)
        }
        (_, overlay) => overlay,
    }
}


#[cfg(test)]
mod compatibility_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stationary_actor_speeds_are_valid_asset_values() {
        assert_eq!(non_negative_f32(Some(&json!(0)), 5.0, "walkSpeed").unwrap(), 0.0);
        assert_eq!(non_negative_f32(Some(&json!(0.0)), 5.0, "walkSpeed").unwrap(), 0.0);
    }

    #[test]
    fn npc_config_merge_matches_vanilla_null_and_recursive_semantics() {
        let base = json!({
            "scripts": ["/base.lua"],
            "movementParameters": {"walkSpeed": 5, "mass": 1},
            "scriptConfig": {"base": true, "keep": 7}
        });
        let child = json!({
            "scripts": null,
            "movementParameters": {"walkSpeed": 8},
            "scriptConfig": {"base": false}
        });
        assert_eq!(
            merge_npc_config_values(base, child),
            json!({
                "scripts": ["/base.lua"],
                "movementParameters": {"walkSpeed": 8, "mass": 1},
                "scriptConfig": {"base": false, "keep": 7}
            })
        );
    }
    #[test]
    fn lua_physics_override_preserves_variant_movement_multipliers() {
        let fixture = crate::entity::creature::tests::sample_entity();
        let config = fixture.movement.parameters.as_ref();
        let (_, profile) = compile_actor_movement(config, &json!({"walkMultiplier":3,"runMultiplier":2,"jumpMultiplier":4}), config).unwrap();
        let merged = crate::entity::movement::merge_actor_movement_parameters(&profile.parameters, &json!({"gravityEnabled":false})).unwrap();
        let controlled = ActorMovementProfile::from_merged_config(&merged).unwrap();
        assert_eq!(controlled.walk_speed, profile.walk_speed);
        assert_eq!(controlled.run_speed, profile.run_speed);
        assert_eq!(controlled.jump_speed, profile.jump_speed);
        assert!(!controlled.movement.gravity_enabled);
    }

}

/// `health` maximum, or 0 when the entity has no `health` resource or it has
/// no maximum (Vanilla reads a missing resource as 0).
pub(crate) fn health_maximum(status: &StatusControllerState) -> f32 {
    status.stats.resource_max("health").ok().flatten().unwrap_or(0.0)
}
