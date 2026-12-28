//! Exact Vanilla Player inventory NetElement decoding.
//!
//! Vanilla embeds `PlayerInventory` as element 11 of the Player top-level
//! `NetElementGroup`.  The inventory itself is another static group whose
//! element order is compiled from `/player.config`.  This module decodes the
//! initial full state and applies sparse group deltas without attempting to
//! decode unrelated Player components that follow the inventory.

use crate::{
    item::InventoryBagDefinition,
    network::protocol::data_stream::DataReader,
    root::ItemDescriptor,
};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::{collections::BTreeMap, sync::Arc};

const PLAYER_INVENTORY_TOP_INDEX: u64 = 11;
const MAX_WIRE_STRING_BYTES: usize = 64 * 1024;
const MAX_CURRENCIES: usize = 4_096;
const EQUIPMENT_COUNT: usize = 8;
const ESSENTIAL_COUNT: usize = 4;

pub const EQUIPMENT_SLOT_NAMES: [&str; EQUIPMENT_COUNT] = [
    "headSlot",
    "chestSlot",
    "legsSlot",
    "backSlot",
    "headCosmeticSlot",
    "chestCosmeticSlot",
    "legsCosmeticSlot",
    "backCosmeticSlot",
];

pub const ESSENTIAL_SLOT_NAMES: [&str; ESSENTIAL_COUNT] = [
    "beamAxe",
    "wireTool",
    "paintTool",
    "inspectionTool",
];

pub const ESSENTIAL_WIRE_NAMES: [&str; ESSENTIAL_COUNT] = [
    "beamaxe",
    "wiretool",
    "painttool",
    "inspectiontool",
];

#[derive(Debug, Clone)]
pub struct PlayerInventoryWireLayout {
    bags: Arc<[InventoryBagDefinition]>,
    custom_bar_groups: usize,
    custom_bar_indexes: usize,
    elements: Arc<[InventoryWireElement]>,
}

#[derive(Debug, Clone)]
enum InventoryWireElement {
    Equipment(usize),
    Bag { name: Arc<str>, index: usize },
    Swap,
    Trash,
    Currencies,
    CustomBarGroup,
    CustomBar { group: usize, index: usize },
    SelectedActionBar,
    Essential(usize),
}

impl PlayerInventoryWireLayout {
    pub fn new(
        bags: &[InventoryBagDefinition],
        custom_bar_groups: usize,
        custom_bar_indexes: usize,
    ) -> Result<Self> {
        let bags = bags.to_vec();
        for bag in &bags {
            if bag.size > usize::from(u8::MAX) + 1 {
                bail!(
                    "Player inventory bag '{}' has {} slots but Vanilla BagSlot uses an 8-bit index",
                    bag.name,
                    bag.size
                );
            }
        }
        if custom_bar_groups > usize::from(u8::MAX) + 1 {
            bail!("Player custom bar group count exceeds the Vanilla 8-bit range");
        }
        if custom_bar_indexes > usize::from(u8::MAX) + 1 {
            bail!("Player custom bar index count exceeds the Vanilla 8-bit range");
        }

        let mut elements = Vec::new();
        for index in 0..EQUIPMENT_COUNT {
            elements.push(InventoryWireElement::Equipment(index));
        }
        for bag in &bags {
            for index in 0..bag.size {
                elements.push(InventoryWireElement::Bag {
                    name: Arc::clone(&bag.name),
                    index,
                });
            }
        }
        elements.push(InventoryWireElement::Swap);
        elements.push(InventoryWireElement::Trash);
        elements.push(InventoryWireElement::Currencies);
        elements.push(InventoryWireElement::CustomBarGroup);
        for group in 0..custom_bar_groups {
            for index in 0..custom_bar_indexes {
                elements.push(InventoryWireElement::CustomBar { group, index });
            }
        }
        elements.push(InventoryWireElement::SelectedActionBar);
        for index in 0..ESSENTIAL_COUNT {
            elements.push(InventoryWireElement::Essential(index));
        }

        Ok(Self {
            bags: Arc::from(bags),
            custom_bar_groups,
            custom_bar_indexes,
            elements: Arc::from(elements),
        })
    }

    pub fn bags(&self) -> &[InventoryBagDefinition] { &self.bags }
    pub fn custom_bar_groups(&self) -> usize { self.custom_bar_groups }
    pub fn custom_bar_indexes(&self) -> usize { self.custom_bar_indexes }
    pub fn element_count(&self) -> usize { self.elements.len() }

    /// Reads single elements, for a caller that reads the group itself to get
    /// at a later Player component (ToolUser).
    pub(crate) fn reader(&self) -> impl FnMut(usize, &mut DataReader<'_>) -> Result<()> + '_ {
        let mut state = self.empty_state();
        move |index, reader| state.read_inventory_element(reader, &self.elements[index])
    }

    fn empty_state(&self) -> PlayerInventoryWireState {
        PlayerInventoryWireState {
            equipment: vec![ItemDescriptor::empty(); EQUIPMENT_COUNT],
            bags: self.bags.iter().map(|bag| {
                (Arc::clone(&bag.name), vec![ItemDescriptor::empty(); bag.size])
            }).collect(),
            swap: ItemDescriptor::empty(),
            trash: ItemDescriptor::empty(),
            currencies: BTreeMap::new(),
            custom_bar_group: 0,
            custom_bar: (0..self.custom_bar_groups).map(|_| {
                vec![CustomBarLink::default(); self.custom_bar_indexes]
            }).collect(),
            selected_action_bar: SelectedActionBarLocation::None,
            essential: vec![ItemDescriptor::empty(); ESSENTIAL_COUNT],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PlayerInventorySlot {
    Equipment { index: u8 },
    Bag { name: Arc<str>, index: u8 },
    Swap,
    Trash,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomBarLink {
    pub primary: Option<PlayerInventorySlot>,
    pub secondary: Option<PlayerInventorySlot>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "index", rename_all = "camelCase")]
pub enum SelectedActionBarLocation {
    #[default]
    None,
    Custom(u8),
    Essential(u8),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerInventoryWireState {
    pub equipment: Vec<ItemDescriptor>,
    pub bags: BTreeMap<Arc<str>, Vec<ItemDescriptor>>,
    pub swap: ItemDescriptor,
    pub trash: ItemDescriptor,
    pub currencies: BTreeMap<Arc<str>, u64>,
    pub custom_bar_group: u64,
    pub custom_bar: Vec<Vec<CustomBarLink>>,
    pub selected_action_bar: SelectedActionBarLocation,
    pub essential: Vec<ItemDescriptor>,
}

impl PlayerInventoryWireState {
    /// `PlayerInventory::hasCountOfItem(descriptor, exactMatch)`: swap,
    /// trash, equipment and every bag (`ItemBag::available`).
    pub fn has_count_of_item(&self, descriptor: &ItemDescriptor, exact_match: bool) -> u64 {
        // Item::matches: same name and, for an exact match, same parameters.
        let count = |item: &ItemDescriptor| if !item.is_null() && item.name() == descriptor.name()
            && (!exact_match || item.parameters() == descriptor.parameters()) { item.count } else { 0 };
        count(&self.swap) + count(&self.trash)
            + self.equipment.iter().map(count).sum::<u64>()
            + self.bags.values().flatten().map(count).sum::<u64>()
    }

    /// Decode the full Player state sent in `EntityCreate.firstNetState`.
    pub fn decode_initial(data: &[u8], layout: &PlayerInventoryWireLayout) -> Result<Self> {
        let mut reader = DataReader::new(data);
        if !reader.read_bool().context("read Player NetElementTop full-state flag")? {
            bail!("Player EntityCreate first network state is a delta, not a full state");
        }
        skip_player_prefix_full(&mut reader)?;
        let mut state = layout.empty_state();
        state.read_inventory_full(&mut reader, layout)
            .context("decode full PlayerInventory NetElement state")?;
        state.validate_shape(layout)?;
        Ok(state)
    }

    /// Apply either a full replacement or a sparse Player top-level delta.
    /// Returns true when the inventory element was present.
    pub fn apply_player_net_state(
        &mut self,
        data: &[u8],
        layout: &PlayerInventoryWireLayout,
    ) -> Result<bool> {
        if data.is_empty() {
            return Ok(false);
        }
        let mut reader = DataReader::new(data);
        if reader.read_bool().context("read Player NetElementTop state flag")? {
            skip_player_prefix_full(&mut reader)?;
            let mut replacement = layout.empty_state();
            replacement.read_inventory_full(&mut reader, layout)?;
            replacement.validate_shape(layout)?;
            *self = replacement;
            return Ok(true);
        }

        let mut top_index = reader.read_vlq_u64().context("read Player delta group index")?;
        let mut inventory_changed = false;
        let mut last_index = 0u64;
        while top_index != 0 {
            if top_index <= last_index {
                bail!("Player NetElement delta indexes are not strictly increasing");
            }
            last_index = top_index;
            if top_index < PLAYER_INVENTORY_TOP_INDEX {
                skip_player_prefix_delta_element(&mut reader, top_index)?;
                top_index = reader.read_vlq_u64().context("read next Player delta group index")?;
                continue;
            }
            if top_index == PLAYER_INVENTORY_TOP_INDEX {
                self.read_inventory_delta(&mut reader, layout)?;
                self.validate_shape(layout)?;
                inventory_changed = true;
                // The inventory delta consumed its own group terminator.  The
                // next value is the next top-level Player group index.
                top_index = reader.read_vlq_u64().context("read Player delta index after inventory")?;
                continue;
            }
            // All following top-level elements are unrelated components with
            // their own nested schemas. Group indexes are sorted, so the
            // inventory cannot appear after this point.
            break;
        }
        Ok(inventory_changed)
    }

    pub fn descriptor_at(&self, slot: &PlayerInventorySlot) -> Option<&ItemDescriptor> {
        match slot {
            PlayerInventorySlot::Equipment { index } => self.equipment.get(usize::from(*index)),
            PlayerInventorySlot::Bag { name, index } => self.bags.get(name.as_ref())
                .and_then(|bag| bag.get(usize::from(*index))),
            PlayerInventorySlot::Swap => Some(&self.swap),
            PlayerInventorySlot::Trash => Some(&self.trash),
        }.filter(|descriptor| !descriptor.is_empty())
    }

    pub fn replace_descriptor(&mut self, slot: &PlayerInventorySlot, descriptor: ItemDescriptor) -> Result<()> {
        match slot {
            PlayerInventorySlot::Equipment { index } => {
                *self.equipment.get_mut(usize::from(*index))
                    .with_context(|| format!("equipment slot index {index} is out of bounds"))? = descriptor;
            }
            PlayerInventorySlot::Bag { name, index } => {
                let bag = self.bags.get_mut(name.as_ref())
                    .with_context(|| format!("unknown Player inventory bag '{name}'"))?;
                *bag.get_mut(usize::from(*index))
                    .with_context(|| format!("bag '{name}' slot index {index} is out of bounds"))? = descriptor;
            }
            PlayerInventorySlot::Swap => self.swap = descriptor,
            PlayerInventorySlot::Trash => self.trash = descriptor,
        }
        Ok(())
    }

    pub fn primary_held_slot(&self) -> Option<PlayerInventorySlot> {
        if !self.swap.is_empty() {
            return Some(PlayerInventorySlot::Swap);
        }
        let SelectedActionBarLocation::Custom(index) = self.selected_action_bar else {
            return None;
        };
        self.selected_custom_link(index).and_then(|link| link.primary.clone())
    }

    pub fn secondary_held_slot(&self) -> Option<PlayerInventorySlot> {
        if !self.swap.is_empty() {
            return None;
        }
        let SelectedActionBarLocation::Custom(index) = self.selected_action_bar else {
            return None;
        };
        self.selected_custom_link(index).and_then(|link| link.secondary.clone())
    }

    pub fn primary_held_descriptor(&self) -> Option<&ItemDescriptor> {
        if !self.swap.is_empty() {
            return Some(&self.swap);
        }
        match self.selected_action_bar {
            SelectedActionBarLocation::None => None,
            SelectedActionBarLocation::Custom(index) => self.selected_custom_link(index)
                .and_then(|link| link.primary.as_ref())
                .and_then(|slot| self.descriptor_at(slot)),
            SelectedActionBarLocation::Essential(index) => self.essential
                .get(usize::from(index))
                .filter(|descriptor| !descriptor.is_empty()),
        }
    }

    pub fn secondary_held_descriptor(&self) -> Option<&ItemDescriptor> {
        let SelectedActionBarLocation::Custom(index) = self.selected_action_bar else {
            return None;
        };
        if !self.swap.is_empty() {
            return None;
        }
        self.selected_custom_link(index)
            .and_then(|link| link.secondary.as_ref())
            .and_then(|slot| self.descriptor_at(slot))
    }

    fn selected_custom_link(&self, index: u8) -> Option<&CustomBarLink> {
        let group = usize::try_from(self.custom_bar_group).ok()?;
        self.custom_bar.get(group)?.get(usize::from(index))
    }

    fn read_inventory_full(
        &mut self,
        reader: &mut DataReader<'_>,
        layout: &PlayerInventoryWireLayout,
    ) -> Result<()> {
        for element in layout.elements.iter() {
            self.read_inventory_element(reader, element)?;
        }
        Ok(())
    }

    fn read_inventory_delta(
        &mut self,
        reader: &mut DataReader<'_>,
        layout: &PlayerInventoryWireLayout,
    ) -> Result<()> {
        if layout.elements.is_empty() {
            bail!("PlayerInventory NetElement layout is empty");
        }
        if layout.elements.len() == 1 {
            return self.read_inventory_element(reader, &layout.elements[0]);
        }
        let mut index = reader.read_vlq_u64().context("read PlayerInventory delta index")?;
        let mut last_index = 0u64;
        while index != 0 {
            if index <= last_index {
                bail!("PlayerInventory NetElement delta indexes are not strictly increasing");
            }
            let zero_based = usize::try_from(index - 1)
                .context("PlayerInventory delta index does not fit usize")?;
            let element = layout.elements.get(zero_based)
                .with_context(|| format!(
                    "PlayerInventory delta index {index} exceeds compiled layout size {}",
                    layout.elements.len()
                ))?;
            self.read_inventory_element(reader, element)
                .with_context(|| format!("decode PlayerInventory delta element {index}"))?;
            last_index = index;
            index = reader.read_vlq_u64().context("read next PlayerInventory delta index")?;
        }
        Ok(())
    }

    fn read_inventory_element(
        &mut self,
        reader: &mut DataReader<'_>,
        element: &InventoryWireElement,
    ) -> Result<()> {
        match element {
            InventoryWireElement::Equipment(index) => {
                self.equipment[*index] = ItemDescriptor::read(reader)?;
            }
            InventoryWireElement::Bag { name, index } => {
                let bag = self.bags.get_mut(name.as_ref())
                    .with_context(|| format!("unknown compiled Player inventory bag '{name}'"))?;
                bag[*index] = ItemDescriptor::read(reader)?;
            }
            InventoryWireElement::Swap => self.swap = ItemDescriptor::read(reader)?,
            InventoryWireElement::Trash => self.trash = ItemDescriptor::read(reader)?,
            InventoryWireElement::Currencies => self.currencies = read_currencies(reader)?,
            InventoryWireElement::CustomBarGroup => self.custom_bar_group = reader.read_vlq_u64()?,
            InventoryWireElement::CustomBar { group, index } => {
                self.custom_bar[*group][*index] = read_custom_bar_link(reader)?;
            }
            InventoryWireElement::SelectedActionBar => {
                self.selected_action_bar = read_selected_action_bar(reader)?;
            }
            InventoryWireElement::Essential(index) => {
                self.essential[*index] = ItemDescriptor::read(reader)?;
            }
        }
        Ok(())
    }

    fn validate_shape(&self, layout: &PlayerInventoryWireLayout) -> Result<()> {
        if self.equipment.len() != EQUIPMENT_COUNT {
            bail!("Player inventory equipment state has invalid length {}", self.equipment.len());
        }
        if self.essential.len() != ESSENTIAL_COUNT {
            bail!("Player inventory essential state has invalid length {}", self.essential.len());
        }
        if self.custom_bar.len() != layout.custom_bar_groups {
            bail!("Player inventory custom bar group count changed unexpectedly");
        }
        for group in &self.custom_bar {
            if group.len() != layout.custom_bar_indexes {
                bail!("Player inventory custom bar index count changed unexpectedly");
            }
        }
        for bag in layout.bags.iter() {
            let slots = self.bags.get(bag.name.as_ref())
                .with_context(|| format!("Player inventory state omitted bag '{}'", bag.name))?;
            if slots.len() != bag.size {
                bail!("Player inventory bag '{}' has an invalid wire size", bag.name);
            }
        }
        if self.custom_bar_group >= layout.custom_bar_groups as u64 && layout.custom_bar_groups != 0 {
            bail!(
                "Player custom bar group {} exceeds configured group count {}",
                self.custom_bar_group,
                layout.custom_bar_groups
            );
        }
        match self.selected_action_bar {
            SelectedActionBarLocation::Custom(index)
                if usize::from(index) >= layout.custom_bar_indexes =>
            {
                bail!("selected custom action bar index {index} is out of range");
            }
            SelectedActionBarLocation::Essential(index)
                if usize::from(index) >= ESSENTIAL_COUNT =>
            {
                bail!("selected essential action bar index {index} is out of range");
            }
            _ => {}
        }
        for group in &self.custom_bar {
            for link in group {
                validate_slot(link.primary.as_ref(), layout)?;
                validate_slot(link.secondary.as_ref(), layout)?;
            }
        }
        Ok(())
    }
}

fn validate_slot(slot: Option<&PlayerInventorySlot>, layout: &PlayerInventoryWireLayout) -> Result<()> {
    let Some(slot) = slot else { return Ok(()); };
    match slot {
        PlayerInventorySlot::Equipment { index } if usize::from(*index) >= EQUIPMENT_COUNT => {
            bail!("custom bar equipment slot index {index} is out of range");
        }
        PlayerInventorySlot::Bag { name, index } => {
            let bag = layout.bags.iter().find(|bag| bag.name.as_ref() == name.as_ref())
                .with_context(|| format!("custom bar references unknown inventory bag '{name}'"))?;
            if usize::from(*index) >= bag.size {
                bail!("custom bar references out-of-range slot {index} in bag '{name}'");
            }
        }
        _ => {}
    }
    Ok(())
}

fn read_currencies(reader: &mut DataReader<'_>) -> Result<BTreeMap<Arc<str>, u64>> {
    let count = reader.read_length()?;
    if count > MAX_CURRENCIES {
        bail!("Player currency map exceeds safety limit: {count}");
    }
    let mut currencies = BTreeMap::new();
    for _ in 0..count {
        let name = Arc::<str>::from(read_limited_string(reader, "currency name")?);
        let value = reader.read_u64()?;
        if currencies.insert(Arc::clone(&name), value).is_some() {
            bail!("duplicate Player currency '{name}' in wire state");
        }
    }
    Ok(currencies)
}

fn read_custom_bar_link(reader: &mut DataReader<'_>) -> Result<CustomBarLink> {
    Ok(CustomBarLink {
        primary: read_maybe_inventory_slot(reader)?,
        secondary: read_maybe_inventory_slot(reader)?,
    })
}

fn read_maybe_inventory_slot(reader: &mut DataReader<'_>) -> Result<Option<PlayerInventorySlot>> {
    if !reader.read_bool()? {
        return Ok(None);
    }
    let variant = reader.read_u8()?;
    let slot = match variant {
        0 => PlayerInventorySlot::Equipment { index: reader.read_u8()? },
        1 => PlayerInventorySlot::Bag {
            name: Arc::from(read_limited_string(reader, "BagSlot name")?),
            index: reader.read_u8()?,
        },
        2 => PlayerInventorySlot::Swap,
        3 => PlayerInventorySlot::Trash,
        _ => bail!("unknown InventorySlot Variant type index {variant}"),
    };
    Ok(Some(slot))
}

fn read_selected_action_bar(reader: &mut DataReader<'_>) -> Result<SelectedActionBarLocation> {
    match reader.read_u8()? {
        0 => Ok(SelectedActionBarLocation::None),
        1 => Ok(SelectedActionBarLocation::Custom(reader.read_u8()?)),
        2 => Ok(SelectedActionBarLocation::Essential(reader.read_u8()?)),
        index => bail!("unknown SelectedActionBarLocation MVariant type index {index}"),
    }
}

fn skip_player_prefix_full(reader: &mut DataReader<'_>) -> Result<()> {
    // Player registration order before m_inventory.
    let _state = reader.read_vlq_u64()?;
    let _shifting = reader.read_bool()?;
    let _x_aim = reader.read_vlq_i64()?;
    let _y_aim = reader.read_vlq_i64()?;
    skip_humanoid_identity(reader)?;
    skip_damage_team(reader)?;
    let _landed_event = reader.read_vlq_u64()?;
    let _chat_message = read_limited_string(reader, "Player chat message")?;
    let _new_chat_event = reader.read_vlq_u64()?;
    let _emote = read_limited_string(reader, "Player emote")?;
    Ok(())
}

fn skip_player_prefix_delta_element(reader: &mut DataReader<'_>, index: u64) -> Result<()> {
    match index {
        1 => { let _ = reader.read_vlq_u64()?; }
        2 => { let _ = reader.read_bool()?; }
        3 | 4 => { let _ = reader.read_vlq_i64()?; }
        5 => skip_humanoid_identity(reader)?,
        6 => skip_damage_team(reader)?,
        7 => { let _ = reader.read_vlq_u64()?; }
        8 => { let _ = read_limited_string(reader, "Player chat message delta")?; }
        9 => { let _ = reader.read_vlq_u64()?; }
        10 => { let _ = read_limited_string(reader, "Player emote delta")?; }
        _ => bail!("cannot skip unsupported Player prefix NetElement index {index}"),
    }
    Ok(())
}

fn skip_humanoid_identity(reader: &mut DataReader<'_>) -> Result<()> {
    for field in ["name", "species"] {
        let _ = read_limited_string(reader, field)?;
    }
    let gender = reader.read_u8()?;
    if gender > 1 {
        bail!("unknown HumanoidIdentity gender {gender}");
    }
    for field in [
        "hairGroup",
        "hairType",
        "hairDirectives",
        "bodyDirectives",
        "emoteDirectives",
        "facialHairGroup",
        "facialHairType",
        "facialHairDirectives",
        "facialMaskGroup",
        "facialMaskType",
        "facialMaskDirectives",
        "personality.idle",
        "personality.armIdle",
    ] {
        let _ = read_limited_string(reader, field)?;
    }
    for field in ["headOffset.x", "headOffset.y", "armOffset.x", "armOffset.y"] {
        let value = reader.read_f32()?;
        if !value.is_finite() {
            bail!("HumanoidIdentity {field} is non-finite");
        }
    }
    reader.skip(4).context("read HumanoidIdentity color")?;
    if reader.read_bool()? {
        let _ = read_limited_string(reader, "HumanoidIdentity.imagePath")?;
    }
    Ok(())
}

/// Vanilla Player `m_xAimPositionNetState` / `m_yAimPositionNetState`
/// (top-level NetElements 3 and 4, fixed point base 0.003125) from a full
/// state or a sparse delta; each is None when the data does not carry it.
pub fn decode_player_aim(data: &[u8]) -> Result<[Option<f32>; 2]> {
    const AIM_BASE: f64 = 0.003125;
    let mut aim = [None, None];
    if data.is_empty() {
        return Ok(aim);
    }
    let mut reader = DataReader::new(data);
    if reader.read_bool().context("read Player NetElementTop state flag")? {
        let _state = reader.read_vlq_u64()?;
        let _shifting = reader.read_bool()?;
        aim[0] = Some((reader.read_vlq_i64()? as f64 * AIM_BASE) as f32);
        aim[1] = Some((reader.read_vlq_i64()? as f64 * AIM_BASE) as f32);
        return Ok(aim);
    }
    let mut last_index = 0u64;
    loop {
        let index = reader.read_vlq_u64().context("read Player delta group index")?;
        if index == 0 || index > 4 {
            return Ok(aim);
        }
        if index <= last_index {
            bail!("Player NetElement delta indexes are not strictly increasing");
        }
        last_index = index;
        match index {
            3 => aim[0] = Some((reader.read_vlq_i64()? as f64 * AIM_BASE) as f32),
            4 => aim[1] = Some((reader.read_vlq_i64()? as f64 * AIM_BASE) as f32),
            _ => skip_player_prefix_delta_element(&mut reader, index)?,
        }
    }
}

/// Vanilla Player `m_teamNetState` (top-level NetElement 6) from a full
/// state or a sparse delta. `Ok(None)` when a delta does not carry it.
pub fn decode_player_damage_team(data: &[u8]) -> Result<Option<(u8, u16)>> {
    if data.is_empty() {
        return Ok(None);
    }
    let mut reader = DataReader::new(data);
    if reader.read_bool().context("read Player NetElementTop state flag")? {
        let _state = reader.read_vlq_u64()?;
        let _shifting = reader.read_bool()?;
        let _x_aim = reader.read_vlq_i64()?;
        let _y_aim = reader.read_vlq_i64()?;
        skip_humanoid_identity(&mut reader)?;
        return Ok(Some(read_damage_team(&mut reader)?));
    }
    let mut last_index = 0u64;
    loop {
        let index = reader.read_vlq_u64().context("read Player delta group index")?;
        if index == 0 || index > 6 {
            return Ok(None);
        }
        if index <= last_index {
            bail!("Player NetElement delta indexes are not strictly increasing");
        }
        last_index = index;
        if index == 6 {
            return Ok(Some(read_damage_team(&mut reader)?));
        }
        skip_player_prefix_delta_element(&mut reader, index)?;
    }
}

fn read_damage_team(reader: &mut DataReader<'_>) -> Result<(u8, u16)> {
    let team_type = reader.read_u8()?;
    if team_type > 8 {
        bail!("unknown EntityDamageTeam type {team_type}");
    }
    Ok((team_type, reader.read_u16()?))
}

fn skip_damage_team(reader: &mut DataReader<'_>) -> Result<()> {
    let team_type = reader.read_u8()?;
    if team_type > 8 {
        bail!("unknown EntityDamageTeam type {team_type}");
    }
    let _team_number = reader.read_u16()?;
    Ok(())
}

fn read_limited_string(reader: &mut DataReader<'_>, field: &str) -> Result<String> {
    let bytes = reader.read_bytes_limited(MAX_WIRE_STRING_BYTES)
        .with_context(|| format!("read {field}"))?;
    String::from_utf8(bytes).with_context(|| format!("invalid UTF-8 in {field}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::protocol::data_stream::DataWriter;

    fn layout() -> PlayerInventoryWireLayout {
        PlayerInventoryWireLayout::new(
            &[InventoryBagDefinition { name: Arc::from("mainBag"), size: 2 }],
            1,
            2,
        ).unwrap()
    }

    /// `m_bagsNetState` is a sorted map, so `priority` does not order the wire.
    #[test]
    fn bags_are_sent_by_name() {
        let bags = InventoryBagDefinition::compile(&serde_json::json!({
            "reagentBag": {"priority": 4, "size": 1},
            "mainBag": {"priority": 1, "size": 1},
            "foodBag": {"priority": 5, "size": 1},
        })).unwrap();
        let names: Vec<_> = bags.iter().map(|bag| bag.name.as_ref()).collect();
        assert_eq!(names, ["foodBag", "mainBag", "reagentBag"]);
    }

    /// PlayerInventory::hasCountOfItem: swap, trash, equipment and bags;
    /// parameters only matter for an exact match.
    #[test]
    fn has_count_of_item_follows_vanilla_matching() {
        let item = |name: &str, count: u64, parameters: serde_json::Value|
            ItemDescriptor::parse(&serde_json::json!({"name": name, "count": count, "parameters": parameters})).unwrap();
        let mut state = layout().empty_state();
        state.bags.get_mut("mainBag").unwrap()[0] = item("coalore", 5, serde_json::json!({}));
        state.bags.get_mut("mainBag").unwrap()[1] = item("coalore", 2, serde_json::json!({"shiny": true}));
        state.swap = item("coalore", 1, serde_json::json!({}));
        state.equipment[0] = item("helmet", 1, serde_json::json!({}));
        let plain = item("coalore", 99, serde_json::json!({}));
        assert_eq!(state.has_count_of_item(&plain, false), 8);
        assert_eq!(state.has_count_of_item(&plain, true), 6);
        assert_eq!(state.has_count_of_item(&item("helmet", 1, serde_json::json!({})), true), 1);
        assert_eq!(state.has_count_of_item(&item("ironore", 1, serde_json::json!({})), false), 0);
    }

    fn write_empty_descriptor(writer: &mut DataWriter) {
        ItemDescriptor::empty().write(writer).unwrap();
    }

    fn write_humanoid(writer: &mut DataWriter) {
        writer.write_string("Test");
        writer.write_string("human");
        writer.write_u8(0);
        for value in ["", "", "", "", "", "", "", "", "", "", "", "idle", "idle"] {
            writer.write_string(value);
        }
        for _ in 0..4 { writer.write_f32(0.0); }
        for _ in 0..4 { writer.write_u8(255); }
        writer.write_bool(false);
    }

    fn initial_fixture() -> Vec<u8> {
        let layout = layout();
        let mut writer = DataWriter::new();
        writer.write_bool(true);
        writer.write_vlq_u64(0);
        writer.write_bool(false);
        writer.write_vlq_i64(0);
        writer.write_vlq_i64(0);
        write_humanoid(&mut writer);
        writer.write_u8(1);
        writer.write_u16(0);
        writer.write_vlq_u64(0);
        writer.write_string("");
        writer.write_vlq_u64(0);
        writer.write_string("");
        for element in layout.elements.iter() {
            match element {
                InventoryWireElement::Currencies => writer.write_vlq_u64(0),
                InventoryWireElement::CustomBarGroup => writer.write_vlq_u64(0),
                InventoryWireElement::CustomBar { .. } => {
                    writer.write_bool(false);
                    writer.write_bool(false);
                }
                InventoryWireElement::SelectedActionBar => writer.write_u8(0),
                _ => write_empty_descriptor(&mut writer),
            }
        }
        writer.into_inner()
    }

    #[test]
    fn decodes_inventory_prefix_without_decoding_later_player_components() {
        let layout = layout();
        let state = PlayerInventoryWireState::decode_initial(&initial_fixture(), &layout).unwrap();
        assert_eq!(state.equipment.len(), 8);
        assert_eq!(state.bags["mainBag"].len(), 2);
        assert_eq!(state.custom_bar.len(), 1);
    }

    #[test]
    fn applies_sparse_inventory_delta() {
        let layout = layout();
        let mut state = PlayerInventoryWireState::decode_initial(&initial_fixture(), &layout).unwrap();
        let currency_element = layout.elements.iter().position(|element| matches!(element, InventoryWireElement::Currencies)).unwrap();
        let mut writer = DataWriter::new();
        writer.write_bool(false);
        writer.write_vlq_u64(PLAYER_INVENTORY_TOP_INDEX);
        writer.write_vlq_u64(currency_element as u64 + 1);
        writer.write_vlq_u64(1);
        writer.write_string("money");
        writer.write_u64(42);
        writer.write_vlq_u64(0);
        writer.write_vlq_u64(0);
        assert!(state.apply_player_net_state(&writer.into_inner(), &layout).unwrap());
        assert_eq!(state.currencies["money"], 42);
    }
}
