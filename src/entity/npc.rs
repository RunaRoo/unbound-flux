//! Vanilla `Npc` / `NpcDatabase` (server master side).
//!
//! An NPC is a `ServerEntity` whose `CreatureState` carries an `NpcState`:
//! the shared actor parts (movement, status, team, touch damage, death,
//! Lua host) are the Monster ones, the NPC parts (NpcVariant, Humanoid
//! state, chat, armor, tools) live here.
//!
//! Entity parameters of an NPC spawn are
//! `{"species", "typeName", "level", "seed", "parameters": overrides}`
//! (DungeonGeneratorWorld::spawnNpc / world.spawnNpc / commands); a plain
//! object without those keys is treated as the overrides.
//!
//! Deliberate gaps (documented in STATUS.md, closed in later alphas):
//! - Offered quests are kept as JSON and replicate as an empty list until
//!   QuestArcDescriptor is ported (stage 3).
//! - Armor / tool status effects and effect emitters are not applied yet.
//! - EmoteProcessor chat emote detection is not ported.

use super::{
    ServerEntity, ServerEntityClass,
    animator::Animator,
    creature::{CreatureCombat, CreatureState},
    net_state::{self as net, NetState},
};
use crate::{
    game::Vec2,
    gameplay_lua::EntityScriptSpec,
    root::{ItemDescriptor, RustRoot},
    starbound_lua::gameplay::types::ScriptContextKind,
    worldgen::random::{RandomSource, StaticPart},
};
use anyhow::{Context, Result, bail};
use serde_json::{Map as JsonMap, Value as JsonValue, json};
use std::{collections::BTreeMap, sync::Arc};

/// `Humanoid::StateNames` order.
pub const HUMANOID_STATE_IDLE: i64 = 0;
pub const HUMANOID_STATE_WALK: i64 = 1;
pub const HUMANOID_STATE_RUN: i64 = 2;
pub const HUMANOID_STATE_JUMP: i64 = 3;
pub const HUMANOID_STATE_FALL: i64 = 4;
pub const HUMANOID_STATE_SWIM: i64 = 5;
pub const HUMANOID_STATE_SWIM_IDLE: i64 = 6;
pub const HUMANOID_STATE_DUCK: i64 = 7;
pub const HUMANOID_STATE_SIT: i64 = 8;
pub const HUMANOID_STATE_LAY: i64 = 9;

/// `HumanoidEmoteNames` order.
pub const EMOTES: [&str; 14] = [
    "Idle", "Blabbering", "Shouting", "Happy", "Sad", "NEUTRAL", "Laugh", "Annoyed", "Oh", "OOOH", "Blink", "Wink",
    "Eat", "Sleep",
];
const EMOTE_BLINK: i64 = 10;

/// ArmorWearer NetElement order.
pub const ARMOR_SLOTS: [&str; 8] =
    ["head", "chest", "legs", "back", "headCosmetic", "chestCosmetic", "legsCosmetic", "backCosmetic"];

#[derive(Debug, Clone)]
pub struct NpcState {
    // NpcVariant (netStore).
    pub species: String,
    pub type_name: String,
    pub level: f32,
    pub seed: u64,
    pub overrides: JsonValue,
    pub initial_script_delta: u32,
    /// `HumanoidIdentity::toJson` form.
    pub identity: JsonValue,
    pub items: BTreeMap<String, ItemDescriptor>,
    pub variant_persistent: bool,
    pub variant_keep_alive: bool,
    pub variant_team: u8,
    pub variant_team_type: u8,
    pub touch_damage: JsonValue,
    // Net state.
    pub aim: [f32; 2],
    pub humanoid_state: i64,
    pub emote: i64,
    pub dance: Option<String>,
    pub chat_counter: u64,
    pub chat_message: String,
    pub chat_portrait: String,
    pub chat_config: JsonValue,
    pub status_text: Option<String>,
    pub offered_quests: JsonValue,
    /// `List<QuestArcDescriptor>` DataStream (encoded at setOfferedQuests).
    pub offered_quests_wire: Vec<u8>,
    /// m_chatMessageUpdated: emote detection pending.
    pub chat_updated: bool,
    /// ArmorWearer::statusEffects of the worn (non-cosmetic) armor, pending
    /// application to the "armor" persistent category (None = applied).
    pub pending_armor_effects: Option<Vec<super::status::PersistentStatusEffect>>,
    pub turn_in_quests: Vec<String>,
    pub shifting: bool,
    pub disable_worn_armor: bool,
    pub death_particle: Option<String>,
    pub drop_pools: Vec<String>,
    pub armor: [ItemDescriptor; 8],
    pub hands: [ItemDescriptor; 2],
    /// Server ActiveItems in the hands (ToolUser items that are NetElements).
    pub active_items: [Option<Box<super::active_item::ActiveItemState>>; 2],
    pub arms: Arc<super::active_item::HumanoidArms>,
    pub pose: super::active_item::HumanoidPose,
    pub firing: [bool; 2],
    // Master timers (Npc members).
    pub emote_cooldown_time: f32,
    pub emote_cooldown: f32,
    pub dance_cooldown: f32,
    pub blink_interval: [f32; 2],
    pub blink_cooldown: f32,
    pub hit_damage_notification_limiter: i32,
    pub hit_damage_notification_limit: i32,
    pub feet_offset: Vec2<f32>,
}

fn f32_of(v: &JsonValue, what: &str) -> Result<f32> {
    let n = v.as_f64().with_context(|| format!("{what} must be a number"))? as f32;
    if !n.is_finite() { bail!("{what} must be finite"); }
    Ok(n)
}
fn vec2_of(v: &JsonValue, what: &str) -> Result<[f32; 2]> {
    let a = v.as_array().with_context(|| format!("{what} must be an array"))?;
    if a.len() != 2 { bail!("{what} must have two numbers"); }
    Ok([f32_of(&a[0], what)?, f32_of(&a[1], what)?])
}

/// Spawn parameters of an NPC entity (see module docs).
struct SpawnParameters {
    species: Option<String>,
    type_name: Option<String>,
    level: Option<f32>,
    seed: Option<u64>,
    overrides: JsonValue,
}
fn spawn_parameters(parameters: &JsonValue) -> SpawnParameters {
    let has_shape = ["kind", "typeName", "parameters", "species", "level"].iter().any(|k| parameters.get(*k).is_some());
    if !has_shape {
        return SpawnParameters { species: None, type_name: None, level: None, seed: None, overrides: parameters.clone() };
    }
    let mut overrides = parameters.get("parameters").cloned().unwrap_or_else(|| json!({}));
    // DungeonGeneratorWorld::spawnNpc: dungeon NPCs default to persistent.
    if parameters.get("kind").is_some() {
        if let Some(o) = overrides.as_object_mut() { o.entry("persistent").or_insert(json!(true)); }
    }
    SpawnParameters {
        species: parameters.get("species").and_then(JsonValue::as_str).map(str::to_owned),
        type_name: parameters.get("typeName").and_then(JsonValue::as_str).map(str::to_owned),
        level: parameters.get("level").and_then(JsonValue::as_f64).map(|v| v as f32),
        seed: parameters.get("seed").and_then(JsonValue::as_u64),
        overrides,
    }
}

/// `SpeciesDefinition::generateHumanoid`.
fn generate_humanoid(root: &RustRoot, species: &str, seed: u64) -> Result<JsonMap<String, JsonValue>> {
    use super::wire::{choose_color_directive, string_array_or_empty, wrapped_string};
    let def = root.species_definition(species)?;
    let mut rand = RandomSource::new(seed);
    let gender: usize = if rand.bool() { 0 } else { 1 };
    let name_gen = def.get("nameGen").and_then(JsonValue::as_array).and_then(|a| a.get(gender)).and_then(JsonValue::as_str);
    let name = match name_gen {
        Some(rules) => root.items().name_generator_arc().generate_name_with(root.assets(), rules, &mut rand)?,
        None => String::new(),
    };
    let genders = def.get("genders").and_then(JsonValue::as_array).context("species.genders must be an array")?;
    let gender_config = genders.get(gender).context("species has no definition for the generated gender")?;
    // randFrom(bodyColorDirectives).
    let body_colors = def.get("bodyColor").and_then(JsonValue::as_array).cloned().unwrap_or_default();
    if body_colors.is_empty() { bail!("species '{species}' has no bodyColor options"); }
    let body_index = rand.u64_range(0, body_colors.len() as u64 - 1) as usize;
    let mut body_color = choose_color_directive(def.get("bodyColor"), body_index)?;
    let alt_opt = rand.u32() as usize;
    let head_opt = rand.u32() as usize;
    let hair_opt = rand.u32() as usize;
    let flag = |key: &str| def.get(key).and_then(JsonValue::as_bool).unwrap_or(false);
    let mut alt_color = String::new();
    if flag("altOptionAsUndyColor") { alt_color = choose_color_directive(def.get("undyColor"), alt_opt)?; }
    let hair = wrapped_string(&string_array_or_empty(gender_config.get("hair"))?, hair_opt).unwrap_or_default();
    let mut hair_color = body_color.clone();
    let hair_group = gender_config.get("hairGroup").and_then(JsonValue::as_str).unwrap_or("hair").to_owned();
    if flag("headOptionAsHairColor") && flag("altOptionAsHairColor") {
        hair_color = choose_color_directive(def.get("hairColor"), head_opt)?;
        hair_color.push_str(&choose_color_directive(def.get("undyColor"), alt_opt)?);
    } else if flag("headOptionAsHairColor") {
        hair_color = choose_color_directive(def.get("hairColor"), head_opt)?;
    }
    if flag("hairColorAsBodySubColor") { body_color.push_str(&hair_color); }
    let (mut facial_hair, mut facial_hair_group, mut facial_hair_directive) = (String::new(), String::new(), String::new());
    if flag("headOptionAsFacialhair") {
        facial_hair = wrapped_string(&string_array_or_empty(gender_config.get("facialHair"))?, head_opt).unwrap_or_default();
        facial_hair_group = gender_config.get("facialHairGroup").and_then(JsonValue::as_str).unwrap_or("").to_owned();
        facial_hair_directive = hair_color.clone();
    }
    let (mut facial_mask, mut facial_mask_group, mut facial_mask_directive) = (String::new(), String::new(), String::new());
    if flag("altOptionAsFacialMask") {
        facial_mask = wrapped_string(&string_array_or_empty(gender_config.get("facialMask"))?, alt_opt).unwrap_or_default();
        facial_mask_group = gender_config.get("facialMaskGroup").and_then(JsonValue::as_str).unwrap_or("").to_owned();
    }
    if flag("bodyColorAsFacialMaskSubColor") { facial_mask_directive.push_str(&body_color); }
    if flag("altColorAsFacialMaskSubColor") { facial_mask_directive.push_str(&alt_color); }
    let mut identity = JsonMap::new();
    identity.insert("name".into(), json!(name));
    identity.insert("species".into(), json!(species));
    identity.insert("gender".into(), json!(if gender == 0 { "male" } else { "female" }));
    identity.insert("hairGroup".into(), json!(hair_group));
    identity.insert("hairType".into(), json!(hair));
    identity.insert("hairDirectives".into(), json!(hair_color));
    identity.insert("bodyDirectives".into(), json!(format!("{body_color}{alt_color}")));
    identity.insert("emoteDirectives".into(), json!(format!("{body_color}{alt_color}")));
    identity.insert("facialHairGroup".into(), json!(facial_hair_group));
    identity.insert("facialHairType".into(), json!(facial_hair));
    identity.insert("facialHairDirectives".into(), json!(facial_hair_directive));
    identity.insert("facialMaskGroup".into(), json!(facial_mask_group));
    identity.insert("facialMaskType".into(), json!(facial_mask));
    identity.insert("facialMaskDirectives".into(), json!(facial_mask_directive));
    Ok(identity)
}

/// `HumanoidIdentity(Json)` defaults applied, written as DataStream.
fn write_identity(w: &mut crate::network::protocol::data_stream::DataWriter, identity: &JsonValue) -> Result<()> {
    let s = |key: &str, default: &str| identity.get(key).and_then(JsonValue::as_str).unwrap_or(default).to_owned();
    let body = s("bodyDirectives", "");
    w.write_string(&s("name", "Humanoid"));
    w.write_string(&s("species", "human"));
    w.write_u8(match s("gender", "male").to_ascii_lowercase().as_str() { "female" => 1, _ => 0 });
    w.write_string(&s("hairGroup", "hair"));
    w.write_string(&s("hairType", "male1"));
    w.write_string(&s("hairDirectives", ""));
    w.write_string(&body);
    w.write_string(&s("emoteDirectives", &body));
    for key in ["facialHairGroup", "facialHairType", "facialHairDirectives", "facialMaskGroup", "facialMaskType", "facialMaskDirectives"] {
        w.write_string(&s(key, ""));
    }
    w.write_string(&s("personalityIdle", "idle.1"));
    w.write_string(&s("personalityArmIdle", "idle.1"));
    for key in ["personalityHeadOffset", "personalityArmOffset"] {
        let v = identity.get(key).map(|v| vec2_of(v, key)).transpose()?.unwrap_or([0.0, 0.0]);
        w.write_f32(v[0]);
        w.write_f32(v[1]);
    }
    // jsonToColor: [r, g, b(, a)] or a named / hex color ("white" default).
    let color = match identity.get("color") {
        Some(JsonValue::Array(c)) if c.len() >= 3 => {
            let n = |i: usize| c.get(i).and_then(JsonValue::as_f64).map_or(255, |v| v.clamp(0.0, 255.0) as u8);
            [n(0), n(1), n(2), if c.len() > 3 { n(3) } else { 255 }]
        }
        Some(JsonValue::String(hex)) if hex.trim_start_matches('#').len() >= 6 && hex.trim_start_matches('#').chars().all(|c| c.is_ascii_hexdigit()) => {
            let h = hex.trim_start_matches('#');
            let b = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(255);
            [b(0), b(2), b(4), if h.len() >= 8 { b(6) } else { 255 }]
        }
        _ => [255, 255, 255, 255],
    };
    for c in color { w.write_u8(c); }
    match identity.get("imagePath").and_then(JsonValue::as_str) {
        Some(path) => { w.write_bool(true); w.write_string(path); }
        None => w.write_bool(false),
    }
    Ok(())
}

fn is_armor_type(root: &RustRoot, descriptor: &ItemDescriptor, slot: &str) -> bool {
    use crate::item::ItemType;
    let Ok(kind) = root.items().item_type(descriptor.name()) else { return false; };
    // EquipmentSlotNames is case-insensitive.
    let slot = slot.to_ascii_lowercase();
    match slot.trim_end_matches("cosmetic") {
        "head" => kind == ItemType::HeadArmor,
        "chest" => kind == ItemType::ChestArmor,
        "legs" => kind == ItemType::LegsArmor,
        "back" => kind == ItemType::BackArmor,
        _ => false,
    }
}

impl NpcState {
    /// `Npc::setItemSlot` (slot names are case-insensitive; wrong armor
    /// types clear the slot like Vanilla's failed `as<HeadArmor>`).
    pub fn set_item_slot(&mut self, root: &RustRoot, slot: &str, descriptor: ItemDescriptor) -> bool {
        let lower = slot.to_ascii_lowercase();
        if let Some(index) = ARMOR_SLOTS.iter().position(|s| s.eq_ignore_ascii_case(&lower)) {
            self.armor[index] = if !descriptor.is_null() && is_armor_type(root, &descriptor, ARMOR_SLOTS[index]) {
                descriptor
            } else {
                ItemDescriptor::empty()
            };
            if index < 4 { self.refresh_armor_effects(root); }
            return true;
        }
        let hand = match lower.as_str() { "primary" => 0, "alt" => 1, _ => return false };
        let mut hands = [self.hands[0].clone(), self.hands[1].clone()];
        hands[hand] = root.items().or_generic(descriptor);
        // ToolUser::setItems: a two-handed primary clears the alt hand.
        let two_handed = |root: &RustRoot, d: &ItemDescriptor| -> bool {
            !d.is_null() && root.items().resolve_config(d, None, None).ok()
                .and_then(|r| r.parameters.get("twoHanded").or_else(|| r.config.get("twoHanded")).and_then(JsonValue::as_bool))
                .unwrap_or(false)
        };
        if two_handed(root, &hands[0]) { hands[1] = ItemDescriptor::empty(); }
        for h in 0..2 {
            let same = self.hands[h].matches(&hands[h], true) && self.hands[h].count() == hands[h].count();
            if same && (self.active_items[h].is_some() || !self.is_active_item(root, &hands[h])) { continue; }
            self.active_items[h] = None;
            // Cancel held fire when the item changes.
            if h == 0 { self.firing = [false, false]; } else { self.firing[1] = false; }
            if self.is_active_item(root, &hands[h]) {
                match super::active_item::ActiveItemState::new(root, &hands[h], self.level, self.seed) {
                    Ok(item) => self.active_items[h] = Some(Box::new(item)),
                    Err(error) => {
                        // A NetElement item without its state would desync the
                        // client: the hand stays empty.
                        tracing::warn!(item = %hands[h].name(), %error, "NPC ActiveItem could not be created; hand left empty");
                        hands[h] = ItemDescriptor::empty();
                    }
                }
            }
            self.hands[h] = hands[h].clone();
        }
        true
    }

    /// `ArmorWearer::statusEffects` (ArmorItem::refreshStatusEffects:
    /// statusEffects, leveledStatusEffects by levelFunction, currentAugment).
    pub fn refresh_armor_effects(&mut self, root: &RustRoot) {
        use super::status::{PersistentStatusEffect, StatModifier};
        let mut effects = Vec::new();
        for item in self.armor.iter().take(4).filter(|d| !d.is_null()) {
            let Ok(resolved) = root.items().resolve_config(item, None, None) else { continue; };
            let instance = crate::starbound_lua::host::json_merge(resolved.config.as_ref().clone(), resolved.parameters.as_ref().clone());
            let list = |v: Option<&JsonValue>| v.and_then(JsonValue::as_array).map(|a| a.iter().filter_map(|e| PersistentStatusEffect::from_json(e).ok()).collect::<Vec<_>>()).unwrap_or_default();
            effects.extend(list(instance.get("statusEffects")));
            let level = instance.get("level").and_then(JsonValue::as_f64).unwrap_or(1.0);
            for config in instance.get("leveledStatusEffects").and_then(JsonValue::as_array).cloned().unwrap_or_default() {
                let Some(function) = config.get("levelFunction").and_then(JsonValue::as_str).and_then(|f| root.entities().named_function(f)) else { continue; };
                let Ok(factor) = super::creature::evaluate_health_function(function, level) else { continue; };
                let factor = factor as f32;
                let Ok(modifier) = StatModifier::from_json(&config) else { continue; };
                effects.push(PersistentStatusEffect::Modifier(match modifier {
                    StatModifier::BaseMultiplier { stat, base_multiplier } => StatModifier::BaseMultiplier { stat, base_multiplier: 1.0 + (base_multiplier - 1.0) * factor },
                    StatModifier::Amount { stat, amount } => StatModifier::Amount { stat, amount: amount * factor },
                    StatModifier::EffectiveMultiplier { stat, effective_multiplier } => StatModifier::EffectiveMultiplier { stat, effective_multiplier: 1.0 + (effective_multiplier - 1.0) * factor },
                }));
            }
            effects.extend(list(instance.get("currentAugment").and_then(|a| a.get("effects"))));
        }
        self.pending_armor_effects = Some(effects);
    }

    fn is_active_item(&self, root: &RustRoot, descriptor: &ItemDescriptor) -> bool {
        !descriptor.is_null() && root.items().item_type(descriptor.name()).ok() == Some(crate::item::ItemType::ActiveItem)
    }

    /// `Npc::getItemSlot`.
    pub fn item_slot(&self, slot: &str) -> JsonValue {
        if let Some(index) = ARMOR_SLOTS.iter().position(|s| s.eq_ignore_ascii_case(slot)) {
            return self.armor[index].to_json();
        }
        for (h, name) in ["primary", "alt"].iter().enumerate() {
            if slot.eq_ignore_ascii_case(name) {
                return match &self.active_items[h] { Some(item) => item.descriptor().to_json(), None => self.hands[h].to_json() };
            }
        }
        self.items.get(slot).map_or(JsonValue::Null, ItemDescriptor::to_json)
    }

    /// `Npc::addChatMessage`.
    pub fn add_chat_message(&mut self, message: String, config: JsonValue, portrait: String) {
        self.chat_message = message;
        self.chat_portrait = portrait;
        self.chat_config = config;
        self.chat_counter = self.chat_counter.wrapping_add(1);
        self.chat_updated = true;
    }

    /// `Npc::addEmote`.
    pub fn add_emote(&mut self, emote: &str) -> Result<()> {
        let index = EMOTES.iter().position(|e| e.eq_ignore_ascii_case(emote))
            .with_context(|| format!("unknown humanoid emote '{emote}'"))?;
        self.emote = index as i64;
        self.emote_cooldown = self.emote_cooldown_time;
        Ok(())
    }

    /// `Npc::setDance` (DanceDatabase duration).
    pub fn set_dance(&mut self, root: &RustRoot, dance: Option<String>) -> Result<()> {
        if let Some(name) = &dance {
            self.dance_cooldown = dance_duration(root, name)?;
        }
        self.dance = dance;
        Ok(())
    }

    /// Master part of `Npc::update` after movement: humanoid state from the
    /// movement controller, emote / dance cooldowns and blinking.
    pub fn tick_master(&mut self, dt: f32, flags: HumanoidMovementFlags, seed_entropy: u64) {
        if self.hit_damage_notification_limiter > 0 { self.hit_damage_notification_limiter -= 1; }
        self.humanoid_state = match flags.lounge {
            Some(orientation) => orientation,
            None if flags.ground_movement => {
                if flags.running { HUMANOID_STATE_RUN }
                else if flags.walking { HUMANOID_STATE_WALK }
                else if flags.crouching { HUMANOID_STATE_DUCK }
                else { HUMANOID_STATE_IDLE }
            }
            None if flags.liquid_movement => if flags.x_velocity.abs() > 0.0 { HUMANOID_STATE_SWIM } else { HUMANOID_STATE_SWIM_IDLE },
            None => if flags.y_velocity > 0.0 { HUMANOID_STATE_JUMP } else { HUMANOID_STATE_FALL },
        };
        // Humanoid::setState resets the animation timer; animate(dt).
        if self.pose.state != self.humanoid_state { self.pose.animation_timer = 0.0; }
        self.pose.state = self.humanoid_state;
        self.pose.animation_timer += dt;
        self.pose.moving_backwards = flags.moving_backwards;
        self.pose.facing = flags.facing;
        // GameTimer::tick: true once the timer runs out.
        if self.emote_cooldown > 0.0 {
            self.emote_cooldown -= dt;
            if self.emote_cooldown <= 0.0 { self.emote = 0; }
        }
        if self.dance_cooldown > 0.0 {
            self.dance_cooldown -= dt;
            if self.dance_cooldown <= 0.0 { self.dance = None; }
        }
        self.blink_cooldown -= dt;
        if self.blink_cooldown <= 0.0 {
            let mut rand = RandomSource::new(self.seed ^ seed_entropy);
            self.blink_cooldown = rand.f32_range(self.blink_interval[0], self.blink_interval[1].max(self.blink_interval[0]));
            if self.emote == 0 {
                self.emote = EMOTE_BLINK;
                self.emote_cooldown = self.emote_cooldown_time;
            }
        }
    }
}

/// Movement facts `Npc::update` derives the humanoid state from.
#[derive(Debug, Clone, Copy, Default)]
pub struct HumanoidMovementFlags {
    pub ground_movement: bool,
    pub liquid_movement: bool,
    pub running: bool,
    pub walking: bool,
    pub crouching: bool,
    pub x_velocity: f32,
    pub y_velocity: f32,
    /// LoungeAnchor orientation as a humanoid state (Sit / Lay / Idle).
    pub lounge: Option<i64>,
    pub moving_backwards: bool,
    pub facing: i8,
}

fn dance_duration(root: &RustRoot, name: &str) -> Result<f32> {
    static DANCES: std::sync::OnceLock<std::sync::Mutex<BTreeMap<String, f32>>> = std::sync::OnceLock::new();
    let cache = DANCES.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()));
    if let Some(duration) = cache.lock().ok().and_then(|c| c.get(name).copied()) { return Ok(duration); }
    let mut found = None;
    for path in root.assets().scan_suffix(".dance") {
        let Ok(config) = root.assets().read_json(&path) else { continue; };
        let Some(dance_name) = config.get("name").and_then(JsonValue::as_str) else { continue; };
        let duration = config.get("duration").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
        if let Ok(mut c) = cache.lock() { c.insert(dance_name.to_owned(), duration); }
        if dance_name == name { found = Some(duration); }
    }
    found.with_context(|| format!("unknown dance '{name}'"))
}

/// Vanilla `NpcDatabase::generateNpcVariant` + `Npc::Npc` + `Npc::init`
/// (master): builds the CreatureState of an NPC entity.
/// Vanilla `NpcVariant` as `NpcDatabase::generateNpcVariant` produces it
/// (the parts with random draws, plus what `Npc::Npc` reads from them).
pub struct NpcVariant {
    pub type_name: String,
    pub species: String,
    pub level: f32,
    pub seed: u64,
    pub overrides: JsonValue,
    pub config: JsonValue,
    pub scripts: Vec<String>,
    pub initial_script_delta: u32,
    pub script_config: JsonValue,
    pub species_def: Arc<JsonValue>,
    pub humanoid_config: Arc<JsonValue>,
    /// `HumanoidIdentity::toJson` form.
    pub identity: JsonValue,
    pub movement_parameters: JsonValue,
    pub innate: Vec<super::status::PersistentStatusEffect>,
    pub touch_damage: JsonValue,
    pub items: BTreeMap<String, ItemDescriptor>,
}

impl NpcVariant {
    /// `NpcDatabase::writeNpcVariantToJson` (root.npcVariant).
    pub fn to_json(&self) -> Result<JsonValue> {
        let config = &self.config;
        let team_type = config.get("damageTeamType").and_then(JsonValue::as_str).unwrap_or("enemy");
        super::wire::team_type_code(team_type)?;
        Ok(json!({
            "species": self.species,
            "typeName": self.type_name,
            "level": self.level,
            "seed": self.seed,
            "overrides": self.overrides,
            "initialScriptDelta": self.initial_script_delta,
            "humanoidIdentity": self.identity,
            "items": self.items.iter().map(|(slot, item)| (slot.clone(), item.to_json())).collect::<JsonMap<_, _>>(),
            "persistent": config.get("persistent").and_then(JsonValue::as_bool).unwrap_or(false),
            "keepAlive": config.get("keepAlive").and_then(JsonValue::as_bool).unwrap_or(false),
            "damageTeam": config.get("damageTeam").and_then(JsonValue::as_u64).unwrap_or(0).min(255),
            "damageTeamType": team_type.to_ascii_lowercase(),
        }))
    }
}

/// Vanilla `NpcDatabase::generateNpcVariant(species, typeName, level, seed,
/// overrides)`; without a species the first known one is used (spawn path).
pub fn generate_variant(root: &RustRoot, species: Option<String>, type_name: &str, level_in: f32, seed: u64, overrides: JsonValue) -> Result<NpcVariant> {
    let archetype = root.entities().npc(type_name)
        .with_context(|| format!("unknown NPC type '{type_name}'"))?;
    let config = super::database::merge_npc_config_values(archetype.configuration.as_ref().clone(), overrides.clone());
    let species = match species
        .or_else(|| overrides.get("identity").and_then(|i| i.get("species")).and_then(JsonValue::as_str).map(str::to_owned)) {
        Some(species) => species.to_ascii_lowercase(),
        None => root.first_species().context("NPC has no species and the assets define none")?,
    };

    let mut rand = RandomSource::new(seed);
    let variance = config.get("levelVariance").map(|v| vec2_of(v, "levelVariance")).transpose()?.unwrap_or([0.0, 0.0]);
    let level = rand.f32_range(level_in + variance[0], level_in + variance[1]).max(0.0);
    let scripts: Vec<String> = config.get("scripts").and_then(JsonValue::as_array)
        .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    let initial_script_delta = config.get("initialScriptDelta").and_then(JsonValue::as_u64).unwrap_or(5) as u32;
    let script_config = config.get("scriptConfig").cloned().unwrap_or(JsonValue::Null);

    let species_def = root.species_definition(&species)?;
    let humanoid_config = match config.get("humanoidConfig").and_then(JsonValue::as_str) {
        Some(path) => root.assets().read_json(path)?,
        None => {
            let path = species_def.get("humanoidConfig").and_then(JsonValue::as_str).unwrap_or("/humanoid.config");
            root.assets().read_json(path)?
        }
    };
    let mut identity = generate_humanoid(root, &species, seed)?;
    if let Some(name) = config.get("npcname").and_then(JsonValue::as_str) {
        identity.insert("name".into(), json!(name));
    } else if let Some(name_gen) = config.get("nameGen").and_then(JsonValue::as_array) {
        let gender = if identity.get("gender").and_then(JsonValue::as_str).is_some_and(|g| g.eq_ignore_ascii_case("female")) { 1 } else { 0 };
        if let Some(rules) = name_gen.get(gender).and_then(JsonValue::as_str) {
            let name = root.items().name_generator_arc().generate_name_with(root.assets(), rules, &mut rand)?;
            identity.insert("name".into(), json!(name));
        }
    }
    let personalities = humanoid_config.get("personalities").and_then(JsonValue::as_array)
        .filter(|p| !p.is_empty()).context("humanoid config has no personalities")?;
    let personality = &personalities[rand.u64_range(0, personalities.len() as u64 - 1) as usize];
    let (idle, arm_idle, head_offset, arm_offset) =
        super::wire::parse_personality(personality.as_array().context("personality must be an array")?)?;
    identity.insert("personalityIdle".into(), json!(idle));
    identity.insert("personalityArmIdle".into(), json!(arm_idle));
    identity.insert("personalityHeadOffset".into(), json!([head_offset.x, head_offset.y]));
    identity.insert("personalityArmOffset".into(), json!([arm_offset.x, arm_offset.y]));
    identity.insert("color".into(), json!([255, 255, 255]));
    let mut identity = JsonValue::Object(identity);
    if let Some(overlay) = config.get("identity").filter(|v| !v.is_null()) {
        identity = crate::starbound_lua::host::json_merge(identity, overlay.clone());
    }

    let mut movement_parameters = crate::starbound_lua::host::json_merge(
        humanoid_config.get("movementParameters").cloned().unwrap_or(JsonValue::Null),
        config.get("movementParameters").cloned().unwrap_or_else(|| json!({})),
    );
    if movement_parameters.get("physicsEffectCategories").is_none_or(JsonValue::is_null) {
        movement_parameters["physicsEffectCategories"] = json!(["npc"]);
    }

    let function = |name: &str, x: f32| -> Result<f32> {
        let f = root.entities().named_function(name).with_context(|| format!("missing function '{name}'"))?;
        Ok(super::creature::evaluate_health_function(f, f64::from(x))? as f32)
    };
    use super::status::{PersistentStatusEffect, StatModifier};
    let mut innate: Vec<PersistentStatusEffect> = config.get("innateStatusEffects").and_then(JsonValue::as_array)
        .map(|list| list.iter().map(PersistentStatusEffect::from_json).collect::<Result<_>>()).transpose()?.unwrap_or_default();
    innate.push(PersistentStatusEffect::Modifier(StatModifier::Amount {
        stat: "powerMultiplier".into(), amount: function("npcLevelPowerMultiplierModifier", level)? }));
    innate.push(PersistentStatusEffect::Modifier(StatModifier::BaseMultiplier {
        stat: "protection".into(), base_multiplier: function("npcLevelProtectionMultiplier", level)? }));
    innate.push(PersistentStatusEffect::Modifier(StatModifier::BaseMultiplier {
        stat: "maxHealth".into(), base_multiplier: function("npcLevelHealthMultiplier", level)? }));
    innate.push(PersistentStatusEffect::Modifier(StatModifier::BaseMultiplier {
        stat: "maxEnergy".into(), base_multiplier: function("npcLevelEnergyMultiplier", level)? }));
    let touch_damage = config.get("touchDamage").cloned().unwrap_or(JsonValue::Null);

    // Items: override, species, default lists by level; colorIndex arrays.
    let mut items = BTreeMap::new();
    if let Some(items_config) = config.get("items").filter(|v| !v.is_null()) {
        let species_items = [items_config.get("override"), items_config.get(&species), items_config.get("default")]
            .into_iter().flatten().find(|v| !v.is_null());
        if let Some(list) = species_items.and_then(JsonValue::as_array) {
            let mut highest = None;
            for entry in list {
                if let Some(min_level) = entry.get(0).and_then(JsonValue::as_f64) {
                    if level >= min_level as f32 { highest = entry.get(1); }
                }
            }
            if let Some(options) = highest.and_then(JsonValue::as_array).filter(|o| !o.is_empty()) {
                let mut random_color_index: i64 = -1;
                let match_color = config.get("matchColorIndices").and_then(JsonValue::as_bool).unwrap_or(false);
                let chosen = &options[rand.u64_range(0, options.len() as u64 - 1) as usize];
                // JsonObject iteration: Flux iterates keys in sorted order.
                for (slot, choices) in chosen.as_object().context("NPC item set must be an object")? {
                    let choices = choices.as_array().filter(|c| !c.is_empty()).context("NPC item slot choices")?;
                    let mut item = ItemDescriptor::parse(&choices[rand.u64_range(0, choices.len() as u64 - 1) as usize])?;
                    if let Some(color) = item.parameters().get("colorIndex").and_then(JsonValue::as_array).cloned() {
                        if !color.is_empty() {
                            if !match_color || random_color_index == -1 {
                                random_color_index = color[rand.u64_range(0, color.len() as u64 - 1) as usize].as_i64().unwrap_or(0);
                            }
                            let mut p = JsonMap::new();
                            p.insert("colorIndex".into(), json!(random_color_index));
                            item = item.apply_parameters(&p);
                        }
                    }
                    items.insert(slot.clone(), item);
                }
            }
        }
    }
    Ok(NpcVariant {
        type_name: type_name.to_owned(), species, level, seed, overrides, scripts, initial_script_delta, script_config,
        species_def, humanoid_config, identity, movement_parameters, innate, touch_damage, items, config,
    })
}

pub fn prepare(entity: &mut ServerEntity, root: &RustRoot, world_level: f32) -> Result<()> {
    if entity.class != ServerEntityClass::Npc || entity.creature.is_some() { return Ok(()); }
    let spawn = spawn_parameters(entity.parameters.as_ref());
    let type_name = spawn.type_name.clone().unwrap_or_else(|| entity.archetype.to_string());
    let seed = spawn.seed.unwrap_or(entity.seed);
    let NpcVariant { species, level, overrides, config, scripts, initial_script_delta, script_config, species_def,
        humanoid_config, identity, movement_parameters, innate, touch_damage, items, .. } =
        generate_variant(root, spawn.species.clone(), &type_name, spawn.level.unwrap_or(world_level), seed, spawn.overrides.clone())?;
    let status_settings = config.get("statusControllerSettings").context("NPC statusControllerSettings")?;
    use super::status::PersistentStatusEffect;
    let disable_worn_armor = config.get("disableWornArmor").and_then(JsonValue::as_bool).unwrap_or(true);
    let drop_pools: Vec<String> = config.get("dropPools").and_then(JsonValue::as_array)
        .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    let variant_persistent = config.get("persistent").and_then(JsonValue::as_bool).unwrap_or(false);
    let variant_keep_alive = config.get("keepAlive").and_then(JsonValue::as_bool).unwrap_or(false);
    let variant_team = config.get("damageTeam").and_then(JsonValue::as_u64).unwrap_or(0).min(255) as u8;
    let team_type_name = config.get("damageTeamType").and_then(JsonValue::as_str).unwrap_or("enemy");
    let variant_team_type = super::wire::team_type_code(team_type_name)?;

    // Npc::Npc: movement, status, persistent effects.
    let movement = super::movement::merge_actor_movement_parameters(root.entities().default_actor_movement(), &movement_parameters)?;
    let polygon = movement.get("standingPoly").and_then(JsonValue::as_array).context("NPC movement requires standingPoly")?
        .iter().map(|p| vec2_of(p, "standingPoly").map(|v| Vec2::new(v[0], v[1]))).collect::<Result<Vec<_>>>()?;
    let mass = movement.get("mass").and_then(JsonValue::as_f64).unwrap_or(1.0) as f32;
    let (body, profile) = super::database::compile_actor_movement(&movement, &json!({}), root.entities().default_movement())?;
    let mut status = super::status::StatusControllerState::from_config(status_settings)?;
    let effects = root.entities().status_effects_arc();
    status.set_persistent_effects(effects.as_ref(), "innate", innate)?;
    let species_effects: Vec<PersistentStatusEffect> = species_def.get("statusEffects").and_then(JsonValue::as_array)
        .map(|list| list.iter().map(PersistentStatusEffect::from_json).collect::<Result<_>>()).transpose()?.unwrap_or_default();
    status.set_persistent_effects(effects.as_ref(), "species", species_effects)?;
    status.set_status_property("species", json!(species));
    if status.status_property("effectDirectives", JsonValue::Null).is_null() {
        status.set_status_property("effectDirectives", species_def.get("effectDirectives").cloned().unwrap_or(json!("")));
    }

    let npc_config = root.assets().read_json("/npcs/npc.config").ok();
    let npc_value = |key: &str| npc_config.as_ref().and_then(|c| c.get(key)).cloned();
    let px = |key: &str| humanoid_config.get(key).and_then(|v| vec2_of(v, key).ok()).map(|v| Vec2::new(v[0] / 8.0, v[1] / 8.0));
    let feet_offset = px("feetOffset").unwrap_or(Vec2::new(0.0, 0.0));
    let mouth_offset = px("mouthOffset").unwrap_or(Vec2::new(0.0, 0.0));
    let blink_interval = npc_value("blinkInterval").and_then(|v| vec2_of(&v, "blinkInterval").ok()).unwrap_or([2.0, 4.0]);

    let mut npc = NpcState {
        species: species.clone(),
        type_name: type_name.clone(),
        level,
        seed,
        overrides,
        initial_script_delta,
        identity,
        items: items.clone(),
        variant_persistent,
        variant_keep_alive,
        variant_team,
        variant_team_type,
        touch_damage: touch_damage.clone(),
        aim: [0.0, 0.0],
        humanoid_state: HUMANOID_STATE_IDLE,
        emote: 0,
        dance: None,
        chat_counter: 0,
        chat_message: String::new(),
        chat_portrait: String::new(),
        chat_config: JsonValue::Null,
        status_text: None,
        offered_quests: json!([]),
        offered_quests_wire: vec![0],
        chat_updated: false,
        pending_armor_effects: None,
        turn_in_quests: Vec::new(),
        shifting: false,
        disable_worn_armor,
        // m_deathParticleBurst = humanoid.defaultDeathParticles().
        death_particle: humanoid_config.get("deathParticles").and_then(JsonValue::as_str).map(str::to_owned),
        drop_pools,
        armor: std::array::from_fn(|_| ItemDescriptor::empty()),
        hands: [ItemDescriptor::empty(), ItemDescriptor::empty()],
        active_items: [None, None],
        arms: Arc::new(super::active_item::HumanoidArms::from_config(root, &humanoid_config)),
        pose: super::active_item::HumanoidPose { facing: 1, ..Default::default() },
        firing: [false, false],
        emote_cooldown_time: npc_value("emoteCooldown").and_then(|v| v.as_f64()).unwrap_or(2.0) as f32,
        emote_cooldown: 0.0,
        dance_cooldown: 0.0,
        blink_interval,
        blink_cooldown: 0.0,
        hit_damage_notification_limiter: 0,
        hit_damage_notification_limit: npc_value("hitDamageNotificationLimit").and_then(|v| v.as_i64()).unwrap_or(2) as i32,
        feet_offset,
    };
    // Npc::init: setItemSlot for each variant item.
    for (slot, item) in items {
        npc.set_item_slot(root, &slot, item);
    }

    let self_damage_poly = crate::combat::geometry::Poly::new(polygon.clone());
    let meta_bound_box = self_damage_poly.bound_box().unwrap_or([0.0, 0.0, 0.0, 0.0]);
    // DungeonGeneratorWorld::spawnNpc: setPosition(position - feetOffset).
    if entity.parameters.get("kind").is_some() {
        entity.transform.position = Vec2::new(entity.transform.position.x - feet_offset.x, entity.transform.position.y - feet_offset.y);
    }
    entity.body = body;
    entity.movement = profile;
    entity.status = status;
    entity.movement_runtime.mass = mass;
    entity.movement_runtime.collision_bounds = entity.movement.collision_bounds;
    entity.vitals.maximum_health = entity.status.stats.resource_max("health")?.context("NPC health maximum")?;
    entity.vitals.health = entity.status.stats.resource("health");
    entity.vitals.invulnerable = entity.status.stats.stat_positive("invulnerable");
    entity.persistent = variant_persistent;
    entity.keep_alive = variant_keep_alive;
    entity.seed = seed;
    entity.script = (!scripts.is_empty()).then(|| EntityScriptSpec {
        context: ScriptContextKind::Npc,
        scripts: scripts.into(),
        config: Arc::new(script_config),
        parameters: entity.parameters.clone(),
        initial_update_delta: initial_script_delta,
    });
    let name = npc.identity.get("name").and_then(JsonValue::as_str).map(str::to_owned);
    entity.creature = Some(Box::new(CreatureState {
        animator: Animator::new(&json!({}), "/npcs/")?,
        polygon: polygon.into(),
        reversed: false,
        level,
        team_type: variant_team_type,
        team: u16::from(variant_team),
        damage_on_touch: false,
        aggressive: false,
        death_particle: String::new(),
        death_sound: String::new(),
        physics_forces: Vec::new(),
        physics_force_regions: Vec::new(),
        name,
        type_label: None,
        display_nametag: false,
        chat: (0, String::new(), String::new()),
        interactive: false,
        damage_bar: 0,
        drop_pool: JsonValue::Null,
        active_skill_name: String::new(),
        mouth_offset,
        animation_parameters: BTreeMap::new(),
        last_wire: None,
        effect_animators: BTreeMap::new(),
        combat: CreatureCombat {
            touch_damage,
            touch_damage_multiplier: 1.0,
            level_power_multiplier: 1.0,
            self_damage_poly,
            meta_bound_box,
            // Npc::shouldDestroy: no knockout phase.
            knockout_time: 0.0,
            ..Default::default()
        },
        npc: Some(Box::new(npc)),
    }));
    Ok(())
}

/// `NpcDatabase::writeNpcVariant` (EntityCreate store).
pub fn net_store(entity: &ServerEntity) -> Result<Vec<u8>> {
    let npc = entity.creature.as_ref().and_then(|c| c.npc.as_ref()).context("NPC state was not prepared")?;
    let mut w = crate::network::protocol::data_stream::DataWriter::new();
    w.write_string(&npc.species);
    w.write_string(&npc.type_name);
    w.write_f32(npc.level);
    w.write_u64(npc.seed);
    w.write_json(&npc.overrides)?;
    w.write_u32(npc.initial_script_delta);
    write_identity(&mut w, &npc.identity)?;
    w.write_vlq_u64(npc.items.len() as u64);
    for (slot, item) in &npc.items {
        w.write_string(slot);
        item.write(&mut w)?;
    }
    w.write_bool(npc.variant_persistent);
    w.write_bool(npc.variant_keep_alive);
    w.write_u8(npc.variant_team);
    w.write_u8(npc.variant_team_type);
    Ok(w.into_inner())
}

fn descriptor_state(item: &ItemDescriptor) -> Result<Vec<u8>> {
    let mut w = crate::network::protocol::data_stream::DataWriter::new();
    item.write(&mut w)?;
    Ok(w.into_inner())
}
fn string_list(list: &[String]) -> NetState {
    NetState::scalar(net::bytes(|w| {
        w.write_vlq_u64(list.len() as u64);
        for s in list { w.write_string(s); }
    }))
}

/// `Npc::setupNetStates` order (master values).
pub fn state(entity: &ServerEntity, c: &CreatureState) -> Result<NetState> {
    use super::creature::{fixed, json, maybe_string};
    let npc = c.npc.as_ref().context("NPC state was not prepared")?;
    let mut fields = vec![
        fixed(npc.aim[0], 0.0625)?,
        fixed(npc.aim[1], 0.0625)?,
        maybe_string(entity.unique_id.as_deref()),
        NetState::scalar(net::bytes(|w| { w.write_u8(c.team_type); w.write_u16(c.team); })),
        NetState::scalar(net::bytes(|w| w.write_vlq_i64(npc.humanoid_state))),
        NetState::scalar(net::bytes(|w| w.write_vlq_i64(npc.emote))),
        maybe_string(npc.dance.as_deref()),
        net::uint(npc.chat_counter),
        net::string(&npc.chat_message),
        net::string(&npc.chat_portrait),
        json(&npc.chat_config)?,
        maybe_string(npc.status_text.as_deref()),
        net::boolean(c.display_nametag),
        net::boolean(c.interactive),
        NetState::scalar(npc.offered_quests_wire.clone()),
        string_list(&npc.turn_in_quests),
        net::boolean(npc.shifting),
        net::boolean(c.damage_on_touch),
        net::boolean(npc.disable_worn_armor),
        maybe_string(npc.death_particle.as_deref()),
        string_list(&npc.drop_pools),
        net::boolean(c.aggressive),
    ];
    let (movement, status) = super::creature::actor_groups(entity, c)?;
    fields.push(movement);
    // EffectEmitter: no active sources yet.
    fields.push(net::uint(0));
    fields.push(status);
    let mut armor = Vec::with_capacity(8);
    for item in &npc.armor { armor.push(NetState::scalar(descriptor_state(item)?)); }
    fields.push(NetState::Group(armor));
    // ToolUser: NetItem hands, fire timers (fixed WorldTimestep; ActiveItems
    // are not FireableItems), item active flags.
    let mut tools = Vec::with_capacity(8);
    for hand in 0..2 {
        tools.push(match &npc.active_items[hand] {
            Some(item) => NetState::NetItem { descriptor: descriptor_state(&item.descriptor())?.into(), item: Some(Box::new(item.net_state()?)) },
            None => NetState::NetItem { descriptor: descriptor_state(&npc.hands[hand])?.into(), item: None },
        });
    }
    for _ in 0..4 { tools.push(fixed(0.0, crate::game::time::WORLD_TIMESTEP)?); }
    tools.push(net::boolean(false));
    tools.push(net::boolean(false));
    fields.push(NetState::Group(tools));
    Ok(NetState::Group(fields))
}

/// `Npc::destroy` drop: `staticRandomFrom(dropPools, seed)`.
pub fn drop_pool(npc: &NpcState) -> Option<String> {
    if npc.drop_pools.is_empty() { return None; }
    let index = crate::worldgen::random::static_i32_range(0, npc.drop_pools.len() as i32 - 1, &[StaticPart::U64(npc.seed)]);
    npc.drop_pools.get(index as usize).cloned()
}

/// `Npc::damageSources` touch part: collision poly unless the config has a
/// poly or line, rotated, scaled by powerMultiplier, NPC id and team.
pub fn damage_sources(entity: &ServerEntity, c: &CreatureState) -> Result<Vec<crate::combat::DamageSource>> {
    let npc = c.npc.as_ref().context("NPC state was not prepared")?;
    let mut sources = Vec::new();
    // ToolUser::damageSources (suppressed while lounging).
    let lounging = entity.movement_runtime.actor.as_ref().is_some_and(|a| a.anchor_state.is_some());
    if !lounging {
        for (hand, item) in npc.active_items.iter().enumerate() {
            if let Some(item) = item {
                sources.extend(super::active_item::damage_sources(item, &npc.pose, &npc.arms, hand));
            }
        }
    }
    let team = super::creature::team(entity)?;
    for source in &mut sources {
        source.source_entity_id = entity.handle.id.0;
        source.team = team;
    }
    sources.extend(touch_damage_source(entity, c)?);
    Ok(sources)
}

pub fn touch_damage_source(entity: &ServerEntity, c: &CreatureState) -> Result<Option<crate::combat::DamageSource>> {
    if !c.damage_on_touch || c.combat.touch_damage.is_null() { return Ok(None); }
    let mut config = c.combat.touch_damage.clone();
    if config.get("poly").is_none() && config.get("line").is_none() {
        let poly: Vec<JsonValue> = c.polygon.iter().map(|p| json!([p.x, p.y])).collect();
        config["poly"] = JsonValue::Array(poly);
    }
    let mut source = crate::combat::DamageSource::from_json(&config)?;
    let rotation = entity.movement_runtime.actor.as_ref().map_or(0.0, |actor| actor.rotation());
    if let crate::combat::DamageArea::Poly(poly) = &mut source.damage_area { if rotation != 0.0 { poly.rotate(rotation); } }
    source.damage *= entity.status.stats.stat("powerMultiplier");
    source.source_entity_id = entity.handle.id.0;
    source.team = super::creature::team(entity)?;
    Ok(Some(source))
}

/// Vanilla: ToolUser::queryShieldHit / Npc::queryHit (world-space shields).
pub fn shield_polys(entity: &ServerEntity) -> Vec<crate::combat::geometry::Poly> {
    let Some(npc) = entity.creature.as_ref().and_then(|c| c.npc.as_ref()) else { return Vec::new(); };
    if entity.movement_runtime.actor.as_ref().is_some_and(|a| a.anchor_state.is_some()) { return Vec::new(); }
    npc.active_items.iter().enumerate().filter_map(|(hand, item)| item.as_ref().map(|item| (hand, item)))
        .flat_map(|(hand, item)| super::active_item::shield_polys(item, &npc.pose, &npc.arms, hand))
        .map(|poly| poly.translated(entity.transform.position)).collect()
}

/// Vanilla: Npc::forceRegions / ToolUser::forceRegions. Suppressed tools
/// contribute neither shields nor forces, just as they contribute no damage.
pub fn force_regions(entity: &ServerEntity) -> Result<Vec<super::physics::force_regions::ForceRegion>> {
    let Some(npc) = entity.creature.as_ref().and_then(|c| c.npc.as_ref()) else { return Ok(Vec::new()); };
    if entity.movement_runtime.actor.as_ref().is_some_and(|a| a.anchor_state.is_some()) { return Ok(Vec::new()); }
    let mut regions = Vec::new();
    for (hand, item) in npc.active_items.iter().enumerate() {
        if let Some(item) = item {
            regions.extend(super::active_item::force_regions(item, &npc.pose, &npc.arms, hand,
                [entity.transform.position.x, entity.transform.position.y])?);
        }
    }
    Ok(regions)
}

/// `Npc::update` master part after the movement tick: lounge orientation /
/// emote, humanoid state, timers.
pub fn tick_entity(entity: &mut ServerEntity, world: &crate::gameplay_lua::GameplayWorldSnapshot, dt: f32, step: u64) {
    let velocity = entity.transform.velocity;
    let mut flags = HumanoidMovementFlags { x_velocity: velocity.x, y_velocity: velocity.y, ..Default::default() };
    let mut lounge_emote = None;
    if let Some(actor) = entity.movement_runtime.actor.as_ref() {
        flags.ground_movement = actor.ground_movement;
        flags.liquid_movement = actor.liquid_movement;
        flags.running = actor.running;
        flags.walking = actor.walking;
        flags.crouching = actor.crouching;
        flags.facing = actor.facing();
        flags.moving_backwards = actor.moving_direction != actor.facing();
        if let Some((anchor_entity, index)) = actor.anchor_state {
            if let Some(anchor) = world.environment.lounge_anchor(anchor_entity, index) {
                use super::environment::LoungeOrientation;
                flags.lounge = Some(match anchor.orientation {
                    LoungeOrientation::Sit => HUMANOID_STATE_SIT,
                    LoungeOrientation::Lay => HUMANOID_STATE_LAY,
                    _ => HUMANOID_STATE_IDLE,
                });
                lounge_emote = anchor.emote.clone();
            }
        }
    }
    let id = entity.handle.id.0;
    let Some(npc) = entity.creature.as_mut().and_then(|c| c.npc.as_mut()) else { return; };
    // requestEmote: only while not already emoting.
    if let Some(emote) = lounge_emote {
        if npc.emote == 0 { let _ = npc.add_emote(&emote); }
    }
    let before = (npc.humanoid_state, npc.emote, npc.dance.clone());
    npc.tick_master(dt, flags, step ^ (id as u64).rotate_left(17));
    if (npc.humanoid_state, npc.emote, npc.dance.clone()) != before { entity.mark_dirty(); }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) fn sample_state() -> NpcState {
        NpcState { species: "human".into(), type_name: "fixture".into(), level: 1.0, seed: 1,
            overrides: json!({}), initial_script_delta: 1, identity: json!({"name":"Fixture"}), items: BTreeMap::new(),
            variant_persistent: false, variant_keep_alive: false, variant_team: 0, variant_team_type: 1,
            touch_damage: JsonValue::Null, aim: [0.0, 0.0], humanoid_state: HUMANOID_STATE_IDLE,
            emote: 0, dance: None, chat_counter: 0, chat_message: String::new(), chat_portrait: String::new(),
            chat_config: JsonValue::Null, status_text: None, offered_quests: json!([]), offered_quests_wire: vec![0], chat_updated: false, pending_armor_effects: None, turn_in_quests: Vec::new(),
            shifting: false, disable_worn_armor: false, death_particle: None, drop_pools: Vec::new(),
            armor: std::array::from_fn(|_| ItemDescriptor::empty()), hands: std::array::from_fn(|_| ItemDescriptor::empty()),
            active_items: [None, None], arms: Arc::new(Default::default()),
            pose: super::super::active_item::HumanoidPose { facing: 1, ..Default::default() }, firing: [false; 2],
            emote_cooldown_time: 2.0, emote_cooldown: 0.0, dance_cooldown: 0.0,
            blink_interval: [1.0, 2.0], blink_cooldown: 0.0, hit_damage_notification_limiter: 0,
            hit_damage_notification_limit: 2, feet_offset: Vec2::new(0.0, 0.0) }
    }
    #[test]
    fn lounge_suppresses_tool_damage_shields_and_forces() {
        let mut entity = super::super::creature::tests::sample_entity();
        let mut npc = sample_state();
        let mut item = super::super::active_item::tests::sample_item();
        item.shield_polys = vec![vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]];
        item.force_regions.push(json!({"type":"RadialForceRegion","center":[1,2],"outerRadius":3,
            "innerRadius":0,"targetRadialVelocity":2,"controlForce":5}));
        item.damage_sources.push(crate::combat::DamageSource::from_json(&json!({"poly":[[0,0]],"damage":1})).unwrap());
        npc.active_items[0] = Some(Box::new(item));
        entity.creature.as_mut().unwrap().npc = Some(Box::new(npc));
        assert_eq!(shield_polys(&entity).len(), 1);
        assert_eq!(force_regions(&entity).unwrap().len(), 1);
        assert_eq!(damage_sources(&entity, entity.creature.as_ref().unwrap()).unwrap().len(), 1);
        // sample_entity has actor polygons but no /default_movement.config;
        // supply that config's required base collisionPoly for this fixture.
        let mut defaults = (*entity.movement.movement_defaults).clone();
        defaults.collision_poly = Some(super::super::physics::PolyF::from_rect(
            &super::super::physics::RectF::from_array(entity.movement.collision_bounds)));
        entity.movement.movement_defaults = Arc::new(defaults);
        entity.movement_runtime.ensure_actor(&entity.movement, [12.5, -0.03125], [1.0, -2.0], 1)
            .unwrap().anchor_state = Some((42, 0));
        assert!(shield_polys(&entity).is_empty());
        assert!(force_regions(&entity).unwrap().is_empty());
        assert!(damage_sources(&entity, entity.creature.as_ref().unwrap()).unwrap().is_empty());
    }
    #[test]
    fn identity_wire_and_dungeon_spawn_shape() {
        let mut w = crate::network::protocol::data_stream::DataWriter::new();
        write_identity(&mut w, &json!({"name": "Ann", "gender": "female", "bodyDirectives": "?b", "color": [1, 2, 3]})).unwrap();
        let bytes = w.into_inner();
        // name, species default "human", gender byte 1.
        assert_eq!(&bytes[..4], &[3, b'A', b'n', b'n']);
        assert_eq!(&bytes[4..10], &[5, b'h', b'u', b'm', b'a', b'n']);
        assert_eq!(bytes[10], 1);
        // emoteDirectives defaults to bodyDirectives; color then no imagePath.
        assert!(bytes.windows(2).filter(|w| w == b"?b").count() == 2);
        assert_eq!(&bytes[bytes.len() - 5..], &[1, 2, 3, 255, 0]);
        let spawn = spawn_parameters(&json!({"kind": "npc", "species": "avian", "typeName": "villager", "parameters": {}}));
        assert_eq!(spawn.species.as_deref(), Some("avian"));
        assert_eq!(spawn.overrides["persistent"], json!(true));
        let plain = spawn_parameters(&json!({"identity": {"name": "X"}}));
        assert!(plain.species.is_none() && plain.overrides["identity"]["name"] == "X");
    }
}

/// `EmoteProcessor::detectEmotes` (/emotes.config emoteBindings).
pub fn detect_emote(root: &RustRoot, chatter: &str) -> &'static str {
    static BINDINGS: std::sync::OnceLock<Vec<(String, &'static str)>> = std::sync::OnceLock::new();
    let bindings = BINDINGS.get_or_init(|| {
        let mut out = Vec::new();
        if let Ok(config) = root.assets().read_json("/emotes.config") {
            if let Some(map) = config.get("emoteBindings").and_then(JsonValue::as_object) {
                for (emote, texts) in map {
                    let Some(name) = EMOTES.iter().find(|e| e.eq_ignore_ascii_case(emote)).copied() else { continue; };
                    for text in texts.as_array().into_iter().flatten().filter_map(JsonValue::as_str) {
                        out.push((text.to_owned(), name));
                    }
                }
            }
        }
        out
    });
    if chatter.is_empty() { return "Idle"; }
    let (mut caps, mut no_caps) = (0, 0);
    for c in chatter.chars() {
        if c.to_uppercase().ne(c.to_lowercase()) {
            if c.is_uppercase() { caps += 1; } else { no_caps += 1; }
        }
    }
    let mut result = if caps > no_caps { "Shouting" } else { "Blabbering" };
    let mut best = -1.0f32;
    for (text, emote) in bindings {
        if let Some(p) = chatter.find(text.as_str()) {
            let r = p as f32 + text.len() as f32 * 0.01;
            if r > best { best = r; result = emote; }
        }
    }
    result
}
