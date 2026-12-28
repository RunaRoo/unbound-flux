//! Vanilla portraits: `Humanoid::renderPortrait`, the clothing part of
//! `ArmorWearer::setupHumanoidClothingDrawables`, `NpcDatabase::npcPortrait`
//! and `Monster::portrait`, as `Drawable::toJson` values.

use super::animator::ImageDrawable;
use crate::root::{ItemDescriptor, RustRoot};
use anyhow::{bail, Context, Result};
use serde_json::Value as JsonValue;

/// `PortraitMode` (PortraitModeNames, case-insensitive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortraitMode { Head, Bust, Full, FullNeutral, FullNude, FullNeutralNude }

impl PortraitMode {
    pub fn parse(name: &str) -> Result<Self> {
        Ok(match name.to_ascii_lowercase().as_str() {
            "head" => Self::Head,
            "bust" => Self::Bust,
            "full" => Self::Full,
            "fullneutral" => Self::FullNeutral,
            "fullnude" => Self::FullNude,
            "fullneutralnude" => Self::FullNeutralNude,
            _ => bail!("No such PortraitMode '{name}'"),
        })
    }
}

/// `Humanoid::emoteFrameBase` by HumanoidEmote index.
const EMOTE_FRAME_BASES: [&str; 14] = ["idle", "blabber", "shout", "happy", "sad", "neutral", "laugh", "annoyed",
    "oh", "oooh", "blink", "wink", "eat", "sleep"];

/// What `setupHumanoidClothingDrawables` sets on the Humanoid.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ArmorLook {
    pub head_frameset: String,
    pub head_directives: String,
    pub helmet_mask: String,
    pub back_sleeve_frameset: String,
    pub front_sleeve_frameset: String,
    pub chest_frameset: String,
    pub chest_directives: String,
    pub legs_frameset: String,
    pub legs_directives: String,
    pub back_frameset: String,
    pub back_directives: String,
}

/// One built ArmorItem (`ArmorItem` / `HeadArmor` / `ChestArmor` ...).
struct Armor {
    directory: String,
    config: std::sync::Arc<JsonValue>,
    parameters: std::sync::Arc<JsonValue>,
    directives: String,
}

impl Armor {
    /// `ItemDatabase::item(descriptor, level, seed)` cast to the slot's
    /// armor class; `None` when the item is not that kind of armor.
    fn build(root: &RustRoot, descriptor: &ItemDescriptor, kind: crate::item::ItemType, level: f32, seed: u64) -> Option<Self> {
        if descriptor.is_null() || root.items().item_type(descriptor.name()).ok()? != kind { return None; }
        let resolved = root.items().resolve_config(descriptor, Some(f64::from(level)), Some(seed)).ok()?;
        let mut armor = Self { directory: resolved.directory.to_string(), config: resolved.config, parameters: resolved.parameters, directives: String::new() };
        // ArmorItem::ArmorItem: instance `directives`, else "?" + the
        // wrapped `colorOptions[colorIndex]`.
        armor.directives = armor.instance("directives").and_then(JsonValue::as_str).unwrap_or("").to_owned();
        if armor.directives.is_empty() {
            let index = armor.instance("colorIndex").and_then(JsonValue::as_u64).unwrap_or(0) as usize;
            let default_options = serde_json::json!([""]);
            let options = armor.config.get("colorOptions").filter(|options| options.is_array()).unwrap_or(&default_options);
            // colorDirectivesFromConfig: a palette object is already
            // "?replace;...", so the result starts with "??" like Vanilla's.
            armor.directives = format!("?{}", super::wire::choose_color_directive(Some(options), index).ok()?);
        }
        Some(armor)
    }

    /// `Item::instanceValue`.
    fn instance(&self, key: &str) -> Option<&JsonValue> {
        self.parameters.get(key).filter(|value| !value.is_null()).or_else(|| self.config.get(key))
    }

    /// `AssetPath::relativeTo(directory, config[...])`.
    fn frames(&self, path: &[&str], male: bool) -> String {
        let mut value = self.config.get(if male { "maleFrames" } else { "femaleFrames" });
        for key in path { value = value.and_then(|value| value.get(key)); }
        value.and_then(JsonValue::as_str)
            .and_then(|image| crate::assets::AssetReference::relative_to(&self.directory, image).ok())
            .map(|reference| reference.join()).unwrap_or_default()
    }

    /// `HeadArmor::maskDirectives`.
    fn mask(&self) -> String {
        let mask = self.instance("mask").and_then(JsonValue::as_str).unwrap_or("");
        if mask.is_empty() || mask.contains('?') { return mask.to_owned(); }
        match crate::assets::AssetReference::relative_to(&self.directory, mask) {
            Ok(path) => format!("?addmask={};0;0", path.join()),
            Err(_) => String::new(),
        }
    }
}

/// `ArmorWearer::setupHumanoidClothingDrawables(humanoid, false)`.
/// `slots` are [head, chest, legs, back] then their cosmetic slots; a
/// cosmetic item wins over the regular one.
pub fn armor_look(root: &RustRoot, slots: &[ItemDescriptor; 8], male: bool, level: f32, seed: u64) -> ArmorLook {
    use crate::item::ItemType;
    let pick = |index: usize, kind: ItemType| Armor::build(root, &slots[index + 4], kind, level, seed)
        .or_else(|| Armor::build(root, &slots[index], kind, level, seed));
    let mut look = ArmorLook::default();
    if let Some(head) = pick(0, ItemType::HeadArmor) {
        look.head_frameset = head.frames(&[], male);
        look.helmet_mask = head.mask();
        look.head_directives = head.directives;
    }
    if let Some(chest) = pick(1, ItemType::ChestArmor) {
        look.back_sleeve_frameset = chest.frames(&["backSleeve"], male);
        look.front_sleeve_frameset = chest.frames(&["frontSleeve"], male);
        look.chest_frameset = chest.frames(&["body"], male);
        look.chest_directives = chest.directives;
    }
    if let Some(legs) = pick(2, ItemType::LegsArmor) {
        look.legs_frameset = legs.frames(&[], male);
        look.legs_directives = legs.directives;
    }
    if let Some(back) = pick(3, ItemType::BackArmor) {
        look.back_frameset = back.frames(&[], male);
        look.back_directives = back.directives;
    }
    look
}

/// `Humanoid::renderPortrait(mode)` for an identity in
/// `HumanoidIdentity::toJson` form. `emote` is (HumanoidEmote index,
/// emoteStateSeq).
pub fn humanoid_portrait(root: &RustRoot, identity: &JsonValue, look: &ArmorLook, mode: PortraitMode, emote: (usize, u32)) -> Result<Vec<JsonValue>> {
    let text = |key: &str, default: &str| identity.get(key).and_then(JsonValue::as_str).unwrap_or(default).to_owned();
    let offset = |value: Option<&JsonValue>| -> [f32; 2] {
        let at = |index: usize| value.and_then(|v| v.get(index)).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
        [at(0), at(1)]
    };
    let species = text("species", "human");
    let gender = text("gender", "male").to_ascii_lowercase();
    let body_directives = text("bodyDirectives", "");
    let image_path = identity.get("imagePath").and_then(JsonValue::as_str).map(str::to_owned).unwrap_or_else(|| species.clone());
    let optional = |group: &str, kind: &str| if kind.is_empty() { String::new() } else { format!("/humanoid/{image_path}/{group}/{kind}.png") };

    let mut idle = text("personalityIdle", "idle.1");
    let mut arm_idle = text("personalityArmIdle", "idle.1");
    let mut head_offset = offset(identity.get("personalityHeadOffset"));
    let mut arm_offset = offset(identity.get("personalityArmOffset"));
    if matches!(mode, PortraitMode::FullNeutral | PortraitMode::FullNeutralNude) {
        // SpeciesDefinition::personalities()[0].
        let definition = root.species_definition(&species)?;
        let path = definition.get("humanoidConfig").and_then(JsonValue::as_str).unwrap_or("/humanoid.config");
        let config = root.assets().read_json(path)?;
        let first = config.get("personalities").and_then(|list| list.get(0)).context("humanoid config has no personalities")?;
        idle = first.get(0).and_then(JsonValue::as_str).unwrap_or("idle.1").to_owned();
        arm_idle = first.get(1).and_then(JsonValue::as_str).unwrap_or("idle.1").to_owned();
        head_offset = offset(first.get(2));
        arm_offset = offset(first.get(3));
    }

    let full = matches!(mode, PortraitMode::Full | PortraitMode::FullNeutral | PortraitMode::FullNude | PortraitMode::FullNeutralNude);
    let dressed = !matches!(mode, PortraitMode::FullNude | PortraitMode::FullNeutralNude);
    let helmet_mask = if dressed { look.helmet_mask.as_str() } else { "" };
    let mut drawables = Vec::new();
    let mut add = |frameset: &str, frame: &str, directives: &str, position: [f32; 2]| -> Result<()> {
        if frameset.is_empty() { return Ok(()); }
        let mut drawable = ImageDrawable::make(root.assets(), format!("{frameset}:{frame}{directives}"), 1.0, true, position)?;
        if !full {
            // AssetPath::addDirectives = String::joinWith("?", ...).
            if !drawable.image.ends_with('?') { drawable.image.push('?'); }
            drawable.image.push_str("addmask=/humanoid/portraitMask.png;0;0");
        }
        drawables.push(drawable.to_json());
        Ok(())
    };
    let back_arm = format!("/humanoid/{image_path}/backarm.png");
    let front_arm = format!("/humanoid/{image_path}/frontarm.png");
    let emote_frame = format!("{}.{}", EMOTE_FRAME_BASES.get(emote.0).copied().unwrap_or("idle"), emote.1);

    if mode != PortraitMode::Head {
        add(&back_arm, &arm_idle, &body_directives, arm_offset)?;
        if dressed { add(&look.back_sleeve_frameset, &arm_idle, &look.chest_directives, arm_offset)?; }
        if mode != PortraitMode::Bust && dressed { add(&look.back_frameset, &idle, &look.back_directives, [0.0, 0.0])?; }
    }
    add(&format!("/humanoid/{image_path}/{gender}head.png"), "normal", &body_directives, head_offset)?;
    add(&format!("/humanoid/{image_path}/emote.png"), &emote_frame, &text("emoteDirectives", &body_directives), head_offset)?;
    add(&optional(&text("hairGroup", "hair"), &text("hairType", "male1")), "normal", &format!("{}{helmet_mask}", text("hairDirectives", "")), head_offset)?;
    add(&format!("/humanoid/{image_path}/{gender}body.png"), &idle, &body_directives, [0.0, 0.0])?;
    if mode != PortraitMode::Head && dressed {
        add(&look.legs_frameset, &idle, &look.legs_directives, [0.0, 0.0])?;
        add(&look.chest_frameset, &idle, &look.chest_directives, [0.0, 0.0])?;
    }
    add(&optional(&text("facialHairGroup", ""), &text("facialHairType", "")), "normal", &format!("{}{helmet_mask}", text("facialHairDirectives", "")), head_offset)?;
    add(&optional(&text("facialMaskGroup", ""), &text("facialMaskType", "")), "normal", &format!("{}{helmet_mask}", text("facialMaskDirectives", "")), head_offset)?;
    if dressed { add(&look.head_frameset, "normal", &look.head_directives, head_offset)?; }
    if mode != PortraitMode::Head {
        add(&front_arm, &arm_idle, &body_directives, arm_offset)?;
        if dressed { add(&look.front_sleeve_frameset, &arm_idle, &look.chest_directives, arm_offset)?; }
    }
    Ok(drawables)
}

fn is_male(identity: &JsonValue) -> bool {
    !identity.get("gender").and_then(JsonValue::as_str).is_some_and(|gender| gender.eq_ignore_ascii_case("female"))
}

/// `NpcDatabase::npcPortrait(variant, mode)`: a fresh Humanoid (idle emote)
/// wearing the variant's items. Vanilla quirk kept: `headCosmetic` is put
/// into the regular head slot, so a non-helmet there removes the helmet.
pub fn npc_variant_portrait(root: &RustRoot, variant: &super::npc::NpcVariant, mode: PortraitMode) -> Result<Vec<JsonValue>> {
    let item = |slot: &str| variant.items.iter().find(|(name, _)| name.eq_ignore_ascii_case(slot)).map(|(_, item)| item.clone());
    let mut slots: [ItemDescriptor; 8] = std::array::from_fn(|_| ItemDescriptor::empty());
    for (index, slot) in super::npc::ARMOR_SLOTS.iter().enumerate() {
        if let Some(item) = item(slot) { slots[index] = item; }
    }
    if let Some(cosmetic) = item("headCosmetic") {
        slots[0] = cosmetic;
        slots[4] = ItemDescriptor::empty();
    }
    let look = armor_look(root, &slots, is_male(&variant.identity), variant.level, variant.seed);
    humanoid_portrait(root, &variant.identity, &look, mode, (0, 1))
}

/// `Npc::portrait(mode)` of a live NPC (its worn armor and current emote;
/// the emote animation frame is not tracked server-side: first frame).
pub fn npc_portrait(root: &RustRoot, npc: &super::npc::NpcState, mode: PortraitMode) -> Result<Vec<JsonValue>> {
    let look = armor_look(root, &npc.armor, is_male(&npc.identity), npc.level, npc.seed);
    humanoid_portrait(root, &npc.identity, &look, mode, (usize::try_from(npc.emote).unwrap_or(0), 1))
}

/// `Player::portrait(mode)` from the replicated identity and equipment
/// (level 1, seed 0 item construction: Player items carry their parameters).
pub fn player_portrait(root: &RustRoot, identity: &JsonValue, equipment: &[ItemDescriptor], mode: PortraitMode) -> Result<Vec<JsonValue>> {
    let slots: [ItemDescriptor; 8] = std::array::from_fn(|index| equipment.get(index).cloned().unwrap_or_else(ItemDescriptor::empty));
    let look = armor_look(root, &slots, is_male(identity), 1.0, 0);
    humanoid_portrait(root, identity, &look, mode, (0, 1))
}
