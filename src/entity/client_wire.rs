//! Vanilla client-master combat mirrors. Decode replicated state, never
//! execute Player/weapon/projectile Lua or run a second physics authority.
pub(crate) mod codec;
pub(crate) mod state;
#[cfg(test)]
pub(crate) mod tests;
use super::{
    active_item::{self, ActiveItemState, HumanoidArms, HumanoidPose},
    status::{StatCollectionState, StatModifier},
};
use crate::{
    combat::{Combatant, EntityDamageTeam, geometry::Poly},
    game::{Vec2, WorldGeometry},
    item::{InventoryBagDefinition, PlayerInventoryWireLayout},
    network::protocol::data_stream::DataReader,
    root::{ItemDescriptor, RustRoot},
};
use anyhow::{Context, Result, bail};
use codec::*;
use state::{CurrentState, State, StateReader};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};

/// Asset resolution is cold-path protocol knowledge, independent of Lua
/// execution and world simulation. Fixtures can supply small asset configs.
pub(crate) trait CombatAssets: Send + Sync {
    fn item(&self, descriptor: &ItemDescriptor) -> Result<Option<(ActiveItemState, Vec<Skip>)>>;
    fn arms(&self, species: &str) -> Result<HumanoidArms>;
    fn animator(&self, path: &str) -> Result<Vec<Skip>>;
}
struct RootAssets(Arc<RustRoot>);
impl CombatAssets for RootAssets {
    fn item(&self, descriptor: &ItemDescriptor) -> Result<Option<(ActiveItemState, Vec<Skip>)>> {
        if descriptor.is_null()
            || self.0.items().item_type(descriptor.name())? != crate::item::ItemType::ActiveItem
        {
            return Ok(None);
        }
        let item = ActiveItemState::from_net_descriptor(&self.0, descriptor)?;
        let mut animation = fetch(&self.0, &item.instance["animation"], &item.directory)?;
        if let Some(custom) = item.instance.get("animationCustom") {
            animation = crate::starbound_lua::host::json_merge(animation, custom.clone());
        }
        Ok(Some((item, animator_schema(&animation))))
    }
    fn arms(&self, species: &str) -> Result<HumanoidArms> {
        let definition = self.0.species_definition(species)?;
        let path = definition
            .get("humanoidConfig")
            .and_then(Value::as_str)
            .unwrap_or("/humanoid.config");
        Ok(HumanoidArms::from_config(
            &self.0,
            self.0.assets().read_json(path)?.as_ref(),
        ))
    }
    fn animator(&self, path: &str) -> Result<Vec<Skip>> {
        Ok(animator_schema(self.0.assets().read_json(path)?.as_ref()))
    }
}

#[derive(Debug, Clone, Copy)]
enum DynamicKind {
    Metadata,
    StatusAnimator,
    TechAnimator,
}
#[derive(Debug, Clone)]
struct Dynamic {
    kind: DynamicKind,
    elements: BTreeMap<u64, Vec<Skip>>,
}
impl Dynamic {
    fn new(kind: DynamicKind) -> Self {
        Self {
            kind,
            elements: BTreeMap::new(),
        }
    }
    /// `NetElement::netLoad` of a new element; returns its state.
    fn add(&mut self, id: u64, bytes: &[u8], assets: &dyn CombatAssets) -> Result<State> {
        if self.elements.len() >= 4096 && !self.elements.contains_key(&id) {
            bail!("too many dynamic client elements");
        }
        let mut r = StateReader::new(bytes);
        let schema = match self.kind {
            DynamicKind::Metadata => vec![
                Skip::Int,
                Skip::Float,
                Skip::Optional(Box::new(Skip::Bytes(4))),
            ],
            DynamicKind::StatusAnimator | DynamicKind::TechAnimator => {
                let fields = match optional(&mut r, string)? {
                    Some(path) => assets.animator(&path)?,
                    None => animator_schema(&Value::Null),
                };
                if matches!(self.kind, DynamicKind::TechAnimator) {
                    vec![Skip::Group(fields), Skip::Bool]
                } else {
                    fields
                }
            }
        };
        // An animator's asset path comes first; changes never contain it.
        let path = State::Value(r.since(0));
        skip_group(&mut r, true, &schema)?;
        let fields = r.finish()?;
        self.elements.insert(id, schema);
        Ok(State::Group(vec![path, fields]))
    }
    fn store(&mut self, r: &mut StateReader<'_>, assets: &dyn CombatAssets) -> Result<()> {
        self.elements.clear();
        let mut states = BTreeMap::new();
        let n = count(r, 4096)?;
        for _ in 0..n {
            let id = r.read_vlq_u64()?;
            let data = r.read_bytes_limited(8 * 1024 * 1024)?;
            states.insert(id, self.add(id, &data, assets)?);
        }
        r.set(State::Dynamic(states));
        Ok(())
    }
    fn read(
        &mut self,
        r: &mut StateReader<'_>,
        full: bool,
        assets: &dyn CombatAssets,
    ) -> Result<()> {
        if full || r.read_bool()? {
            return self.store(r, assets);
        }
        let mut states = r.take_dynamic();
        for _ in 0..65536 {
            match r.read_vlq_u64()? {
                0 => {
                    r.set(State::Dynamic(states));
                    return Ok(());
                }
                1 => match r.read_u8()? {
                    0 => {
                        self.elements.clear();
                        states.clear();
                    }
                    // NetElementDynamicGroup ElementRemoval / ElementAddition
                    // carry ElementId as a raw uint32 (netStore uses VLQ).
                    1 => {
                        let id = u64::from(r.read_u32()?);
                        self.elements.remove(&id);
                        states.remove(&id);
                    }
                    2 => {
                        let id = u64::from(r.read_u32()?);
                        let data = r.read_bytes_limited(8 * 1024 * 1024)?;
                        states.insert(id, self.add(id, &data, assets)?);
                    }
                    _ => bail!("invalid dynamic element change"),
                },
                code => {
                    let fields = self.elements.get(&(code - 1)).context("unknown dynamic client element")?;
                    let mut unknown = State::default();
                    let state = match states.get_mut(&(code - 1)) {
                        Some(State::Group(parts)) => &mut parts[1],
                        _ => &mut unknown,
                    };
                    r.part(state, |r| skip_group(r, false, fields))?;
                }
            }
        }
        bail!("unterminated dynamic client delta")
    }
}

#[derive(Debug, Clone, Default)]
pub struct Movement {
    pub poly: Poly,
    pub position: Vec2<f32>,
    pub velocity: Vec2<f32>,
    pub rotation: f32,
    pub facing: i8,
    pub moving: i8,
    pub anchored: bool,
    /// ActorMovementController anchorState: (anchorable entity, position).
    pub anchor: Option<(i32, usize)>,
}
impl Movement {
    /// StarMovementController followed by StarActorMovementController.
    pub fn read(&mut self, r: &mut StateReader<'_>, full: bool, actor: bool) -> Result<()> {
        group(r, full, if actor { 28 } else { 16 }, |i, _, r| {
            match i {
                0 => self.poly = poly(r)?,
                1 => {
                    float(r)?;
                }
                2 => self.position.x = fixed(r, 0.0125)?,
                3 => self.position.y = fixed(r, 0.0125)?,
                4 => self.velocity.x = fixed(r, 0.00625)?,
                5 => self.velocity.y = fixed(r, 0.00625)?,
                6 => self.rotation = fixed(r, 0.01)?,
                10 => {
                    optional(r, float)?;
                }
                13 | 27 => {
                    // MovingCollisionId / EntityAnchorState: entityId, VlqS index.
                    let anchor = optional(r, |r| Ok((r.read_i32()?, r.read_vlq_size()?)))?;
                    if i == 27 {
                        self.anchored = anchor.is_some();
                        self.anchor = anchor.and_then(|(entity, index)| Some((entity, index?)));
                    }
                }
                14 | 15 => {
                    fixed(r, 0.0125)?;
                }
                18 | 19 => {
                    let direction = match r.read_u8()? {
                        0 => -1,
                        1 => 1,
                        _ => bail!("invalid actor direction"),
                    };
                    if i == 18 {
                        self.moving = direction;
                    } else {
                        self.facing = direction;
                    }
                }
                _ => {
                    r.read_bool()?;
                }
            }
            Ok(())
        })
    }
}

#[derive(Debug, Clone)]
struct Hand {
    descriptor: ItemDescriptor,
    item: Option<ActiveItemState>,
    animator: Vec<Skip>,
}
impl Default for Hand {
    fn default() -> Self {
        Self {
            descriptor: ItemDescriptor::empty(),
            item: None,
            animator: Vec::new(),
        }
    }
}
fn fetch(root: &RustRoot, config: &Value, directory: &str) -> Result<Value> {
    match config {
        Value::String(path) => Ok(root
            .assets()
            .read_json(&crate::assets::AssetReference::relative_to(directory, path)?.join())?
            .as_ref()
            .clone()),
        value => Ok(value.clone()),
    }
}
impl Hand {
    fn descriptor(&mut self, r: &mut DataReader<'_>, assets: &dyn CombatAssets) -> Result<()> {
        let descriptor = ItemDescriptor::read(r)?;
        // Vanilla NetItem reuses an item when the descriptor still matches.
        if self.descriptor.matches(&descriptor, true) && self.item.is_some() {
            self.descriptor = descriptor;
            return Ok(());
        }
        self.item = None;
        self.animator.clear();
        if let Some((item, schema)) = assets.item(&descriptor)? {
            self.animator = schema;
            self.item = Some(item);
        }
        self.descriptor = descriptor;
        Ok(())
    }
    fn state(&mut self, r: &mut StateReader<'_>, full: bool) -> Result<()> {
        let item = self
            .item
            .as_mut()
            .context("NetItem element data without an ActiveItem")?;
        group(r, full, 16, |i, full, r| {
            match i {
                0 => skip_group(r, full, &self.animator)?,
                1 => item.holding_item = r.read_bool()?,
                2 => item.back_arm_frame = optional(r, string)?,
                3 => item.front_arm_frame = optional(r, string)?,
                4 => item.two_handed_grip = r.read_bool()?,
                5 => item.recoil = r.read_bool()?,
                6 => item.outside_of_hand = r.read_bool()?,
                7 => item.arm_angle = fixed(r, 0.01)?,
                8 => {
                    item.facing_direction = optional(r, |r| match r.read_u8()? {
                        0 => Ok(-1),
                        1 => Ok(1),
                        _ => bail!("invalid item direction"),
                    })?
                }
                9 => item.damage_sources = sources(r)?,
                10 => item.item_damage_sources = sources(r)?,
                11 => item.shield_polys = polys(r)?,
                12 => item.item_shield_polys = polys(r)?,
                13 => item.force_regions = forces(r)?,
                14 => item.item_force_regions = forces(r)?,
                15 => Skip::JsonMap.read(r, full)?,
                _ => unreachable!(),
            }
            Ok(())
        })
    }
    /// StarToolUser::NetItem opcodes 1 descriptor, 2 store, 3 delta, 0 end.
    fn read(
        &mut self,
        r: &mut StateReader<'_>,
        full: bool,
        assets: &dyn CombatAssets,
    ) -> Result<()> {
        let mut parts = r.take_group(2, full);
        let [descriptor, state] = parts.as_mut_slice() else { unreachable!("two parts") };
        if full {
            r.part(descriptor, |r| self.descriptor(r, assets))?;
            if self.item.is_some() {
                r.part(state, |r| self.state(r, true))?;
            }
        } else {
            for _ in 0..4096 {
                match r.read_u8()? {
                    0 => {
                        r.set(State::Group(parts));
                        return Ok(());
                    }
                    1 => {
                        r.part(descriptor, |r| self.descriptor(r, assets))?;
                        if self.item.is_none() { *state = State::default(); }
                    }
                    2 => r.part(state, |r| self.state(r, true))?,
                    3 => r.part(state, |r| self.state(r, false))?,
                    n => bail!("invalid NetItem opcode {n}"),
                }
            }
            bail!("unterminated NetItem delta");
        }
        r.set(State::Group(parts));
        Ok(())
    }
}

#[derive(Clone)]
pub struct PlayerSchema {
    assets: Arc<dyn CombatAssets>,
    inventory: Arc<PlayerInventoryWireLayout>,
    effects_animator: Vec<Skip>,
    status: Value,
    resources: Vec<String>,
    meta_bound_box: [f32; 4],
}
impl PlayerSchema {
    pub fn new(root: Arc<RustRoot>) -> Result<Self> {
        let config = root.assets().read_json("/player.config")?;
        let inventory = &config["inventory"];
        let bags = InventoryBagDefinition::compile(&inventory["itemBags"])?;
        let layout = PlayerInventoryWireLayout::new(
            &bags,
            inventory
                .get("customBarGroups")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .try_into()?,
            inventory
                .get("customBarIndexes")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .try_into()?,
        )?;
        let status = config["statusControllerSettings"].clone();
        let stats = StatCollectionState::from_config(&status)?;
        if !stats.is_resource("health") {
            bail!("Player status configuration has no health resource");
        }
        let resources = stats.resource_names().map(str::to_owned).collect();
        let effects_animator = animator_schema(&fetch(&root, &config["effectsAnimator"], "/")?);
        let bounds = config["metaBoundBox"]
            .as_array()
            .filter(|a| a.len() == 4)
            .context("Player metaBoundBox")?;
        let mut meta_bound_box = [0.0; 4];
        for (i, value) in bounds.iter().enumerate() {
            meta_bound_box[i] = value.as_f64().context("Player metaBoundBox number")? as f32;
            if !meta_bound_box[i].is_finite() {
                bail!("invalid Player metaBoundBox");
            }
        }
        Ok(Self {
            assets: Arc::new(RootAssets(root)),
            inventory: Arc::new(layout),
            effects_animator,
            status,
            resources,
            meta_bound_box,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Player {
    pub movement: Movement,
    pub team: EntityDamageTeam,
    state: u64,
    hands: [Hand; 2],
    stats: StatCollectionState,
    arms: Arc<HumanoidArms>,
    pose: HumanoidPose,
    species: String,
    valid: bool,
    meta_bound_box: [f32; 4],
    metadata: Dynamic,
    status_animators: Dynamic,
    tech_animators: Dynamic,
    parent_state: Option<u8>,
    tools_suppressed: bool,
    current: CurrentState,
}
impl Player {
    pub fn new(schema: &PlayerSchema) -> Result<Self> {
        Ok(Self {
            movement: Movement::default(),
            team: Default::default(),
            state: 0,
            hands: Default::default(),
            stats: StatCollectionState::from_config(&schema.status)?,
            arms: Arc::new(Default::default()),
            pose: HumanoidPose::default(),
            species: String::new(),
            valid: false,
            meta_bound_box: schema.meta_bound_box,
            metadata: Dynamic::new(DynamicKind::Metadata),
            status_animators: Dynamic::new(DynamicKind::StatusAnimator),
            tech_animators: Dynamic::new(DynamicKind::TechAnimator),
            parent_state: None,
            tools_suppressed: false,
            current: CurrentState::default(),
        })
    }
    fn identity(&mut self, r: &mut DataReader<'_>, assets: &dyn CombatAssets) -> Result<()> {
        string(r)?;
        let species = string(r)?;
        if r.read_u8()? > 1 {
            bail!("invalid Player gender");
        }
        for _ in 0..13 {
            string(r)?;
        }
        for _ in 0..4 {
            float(r)?;
        }
        r.skip(4)?;
        optional(r, string)?;
        if self.species != species {
            self.arms = Arc::new(assets.arms(&species)?);
            self.species = species;
        }
        Ok(())
    }
    fn stats(&mut self, r: &mut StateReader<'_>, full: bool, schema: &PlayerSchema) -> Result<()> {
        group(r, full, 1 + schema.resources.len() * 2, |i, full, r| {
            if i == 0 {
                map(r, full, |r| r.skip(4), |kind, r| {
                    match kind {
                        None | Some(2) => self.stats.clear_modifiers()?,
                        Some(1) => {
                            self.stats.remove_modifier_group(r.read_u32()?)?;
                        }
                        Some(0) => {
                            let id = r.read_u32()?;
                            let n = count(r, 4096)?;
                            let mut modifiers = Vec::with_capacity(n);
                            for _ in 0..n {
                                let kind = r.read_u8()?;
                                let stat = string(r)?;
                                let value = float(r)?;
                                modifiers.push(match kind {
                                    1 => StatModifier::Amount {
                                        stat,
                                        amount: value,
                                    },
                                    2 => StatModifier::BaseMultiplier {
                                        stat,
                                        base_multiplier: value,
                                    },
                                    3 => StatModifier::EffectiveMultiplier {
                                        stat,
                                        effective_multiplier: value,
                                    },
                                    _ => bail!("invalid StatModifier variant"),
                                });
                            }
                            self.stats.set_modifier_group(id, modifiers)?;
                        }
                        _ => bail!("invalid stat map change"),
                    }
                    Ok(())
                })?;
            } else {
                let name = &schema.resources[(i - 1) / 2];
                if i % 2 == 1 {
                    self.stats.set_resource(name, float(r)?)?;
                } else {
                    self.stats.set_resource_locked(name, r.read_bool()?)?;
                }
            }
            Ok(())
        })
    }
    fn field(
        &mut self,
        i: usize,
        r: &mut StateReader<'_>,
        full: bool,
        schema: &PlayerSchema,
    ) -> Result<()> {
        match i {
            0 => self.state = r.read_vlq_u64()?,
            1 => {
                r.read_bool()?;
            }
            2 | 3 => {
                fixed(r, 0.003125)?;
            }
            4 => self.identity(r, schema.assets.as_ref())?,
            5 => self.team = team(r)?,
            6 | 8 => {
                r.read_vlq_u64()?;
            }
            7 | 9 => {
                string(r)?;
            }
            10 => {
                let mut slots = schema.inventory.reader();
                group(r, full, schema.inventory.element_count(), |i, _, r| slots(i, r))?;
            }
            11 => group(r, full, 8, |i, full, r| {
                match i {
                    0 | 1 => self.hands[i].read(r, full, schema.assets.as_ref())?,
                    2..=5 => {
                        fixed(r, 1.0 / 60.0)?;
                    }
                    _ => {
                        r.read_bool()?;
                    }
                }
                Ok(())
            })?,
            12 => group(r, full, 8, |_, _, r| {
                ItemDescriptor::read(r)?;
                Ok(())
            })?,
            13 => skip_group(
                r,
                full,
                &[
                    Skip::Json,
                    Skip::Int,
                    Skip::String,
                    Skip::Bool,
                    Skip::String,
                ],
            )?,
            14 => self.movement.read(r, full, true)?,
            15 => {
                let n = count(r, 4096)?;
                for _ in 0..n {
                    string(r)?;
                    string(r)?;
                }
            }
            16 => skip_group(r, full, &schema.effects_animator)?,
            17 => {
                group(r, full, 5, |i, full, r| {
                    match i {
                        0 => self.stats(r, full, schema)?,
                        1 => {
                            let n = count(r, 65536)?;
                            for _ in 0..n {
                                string(r)?;
                                r.read_json()?;
                            }
                        }
                        2 => {
                            string(r)?;
                        }
                        3 => self.metadata.read(r, full, schema.assets.as_ref())?,
                        4 => self
                            .status_animators
                            .read(r, full, schema.assets.as_ref())?,
                        _ => unreachable!(),
                    }
                    Ok(())
                })?;
            }
            18 => group(r, full, 7, |i, full, r| {
                match i {
                    0 => self.tech_animators.read(r, full, schema.assets.as_ref())?,
                    1 => {
                        self.parent_state = optional(r, |r| {
                            let v = r.read_i32()?;
                            if !(0..=8).contains(&v) {
                                bail!("invalid tech parent state");
                            }
                            Ok(v as u8)
                        })?
                    }
                    2 => {
                        string(r)?;
                    }
                    3 | 4 => {
                        fixed(r, 0.003125)?;
                    }
                    5 => {
                        r.read_bool()?;
                    }
                    6 => self.tools_suppressed = r.read_bool()?,
                    _ => unreachable!(),
                }
                Ok(())
            })?,
            _ => bail!("unexpected Player field"),
        }
        Ok(())
    }
    pub fn apply(&mut self, bytes: &[u8], schema: &PlayerSchema) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut current = std::mem::take(&mut self.current);
        let mut next = self.clone();
        current.read(bytes, |r, full| {
            if full {
                next = Self::new(schema)?;
            } else if !next.valid {
                bail!("Player combat mirror needs a full baseline");
            }
            group(r, full, 19, |i, full, r| next.field(i, r, full, schema))
        })?;
        next.valid = true;
        next.current = current;
        *self = next;
        Ok(())
    }
    pub fn invalidate(&mut self) {
        self.valid = false;
    }
    pub fn valid(&self) -> bool {
        self.valid
    }
    pub fn tick(&mut self, dt: f32) {
        // Player::processStateChanges is not called during teleportation.
        if matches!(self.state, 7 | 8) {
            self.pose = self.tool_pose();
            return;
        }
        let state = if let Some(parent) = self.parent_state {
            [0, 3, 4, 8, 9, 7, 1, 2, 5][parent as usize]
        } else {
            match self.state {
                0..=6 => self.state as i64,
                9 => 7,
                10 => 8,
                _ => 0,
            }
        };
        self.pose.animation_timer += dt;
        if self.pose.state != state {
            self.pose.animation_timer = 0.0;
        }
        self.pose.state = state;
        self.pose = self.tool_pose();
    }
    fn tool_pose(&self) -> HumanoidPose {
        let mut pose = self.pose;
        pose.facing = self.movement.facing;
        pose.moving_backwards = self.movement.moving != self.movement.facing;
        pose.primary_holding = false;
        pose.alt_holding = false;
        pose.two_handed = false;
        for (hand, state) in self.hands.iter().enumerate() {
            if hand == 1
                && self.hands[0]
                    .item
                    .as_ref()
                    .is_some_and(|item| item.two_handed)
            {
                break;
            }
            if let Some(item) = &state.item {
                if hand == 0 || item.two_handed_grip {
                    pose.primary_holding = item.holding_item;
                    pose.two_handed = item.two_handed_grip;
                } else {
                    pose.alt_holding = item.holding_item;
                }
            }
        }
        pose
    }
    /// The network state for a client that enters the World now.
    pub fn full_state(&self) -> Option<Vec<u8>> { self.current.full().filter(|_| self.valid) }
    pub fn meta_bound_box(&self) -> [f32; 4] { self.meta_bound_box }
    /// What `world.entityHealth`, `entityMouthPosition` and `entityHandItem`
    /// answer for this Player (its inventory identity is not known here).
    pub fn gameplay_extra(&self) -> crate::gameplay_lua::GameplayEntityExtra {
        // Player::mouthOffset = Humanoid::mouthOffset(true): turned with the
        // body, then mirrored with the facing.
        let (sin, cos) = self.movement.rotation.sin_cos();
        let [x, y] = self.arms.mouth_offset;
        let facing = if self.movement.facing < 0 { -1.0 } else { 1.0 };
        crate::gameplay_lua::GameplayEntityExtra {
            health: Some([self.stats.resource("health"),
                self.stats.resource_max("health").ok().flatten().unwrap_or(0.0)]),
            mouth_position: Some(Vec2::new(
                self.movement.position.x + (x * cos - y * sin) * facing,
                self.movement.position.y + x * sin + y * cos,
            )),
            hand_items: Some([0, 1].map(|hand| match &self.hands[hand].descriptor {
                empty if empty.is_empty() => Value::Null,
                held => held.to_json(),
            })),
            npc_script_config: None,
            player: None,
        }
    }
    pub fn combatant(&self, id: i32, owner: u16, protected: bool) -> Option<Combatant> {
        if !self.valid {
            return None;
        }
        let pose = self.tool_pose();
        let mut damage_sources = Vec::new();
        let mut shield_polys = Vec::new();
        if self.stats.resource_positive("health")
            && !self.tools_suppressed
            && self.state != 10
            && !matches!(self.state, 7 | 8)
        {
            // Player::update resets this before caching tool damage, then
            // restores backwards animation before later shield/force queries.
            let damage_pose = HumanoidPose {
                moving_backwards: false,
                ..pose
            };
            for (hand, state) in self.hands.iter().enumerate() {
                if let Some(item) = &state.item {
                    damage_sources.extend(active_item::damage_sources(
                        item,
                        &damage_pose,
                        &self.arms,
                        hand,
                    ));
                    shield_polys.extend(
                        active_item::shield_polys(item, &pose, &self.arms, hand)
                            .into_iter()
                            .map(|p| p.translated(self.movement.position)),
                    );
                }
            }
        }
        for source in &mut damage_sources {
            source.source_entity_id = id;
            source.team = self.team;
        }
        // Vanilla Player::metaBoundBox, not merely collision-body bounds.
        Some(Combatant {
            id,
            owner,
            master_only: false,
            position: self.movement.position,
            team: self.team,
            meta_bound_box: self.meta_bound_box,
            hit_poly: Some(self.body()),
            shield_polys,
            hittable: !protected
                && self.stats.resource_positive("health")
                && !matches!(self.state, 7 | 8)
                && !self.stats.stat_positive("invulnerable"),
            damage_sources,
        })
    }
    fn body(&self) -> Poly {
        let mut p = self.movement.poly.clone();
        p.rotate(self.movement.rotation);
        p.translated(self.movement.position)
    }

    pub fn force_regions(&self) -> Result<Vec<super::physics::force_regions::ForceRegion>> {
        let mut out = Vec::new();
        let pose = self.tool_pose();
        if self.valid
            && self.stats.resource_positive("health")
            && !self.tools_suppressed
            && self.state != 10
            && !matches!(self.state, 7 | 8)
        {
            for (hand, state) in self.hands.iter().enumerate() {
                if let Some(item) = &state.item {
                    out.extend(active_item::force_regions(
                        item,
                        &pose,
                        &self.arms,
                        hand,
                        [self.movement.position.x, self.movement.position.y],
                    )?);
                }
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct ClientProjectile {
    pub projectile: super::projectile::Projectile,
    movement: Movement,
    valid: bool,
    current: CurrentState,
}
impl ClientProjectile {
    pub fn new(
        store: &[u8],
        db: &super::projectile::ProjectileDatabase,
        geometry: WorldGeometry,
    ) -> Result<Self> {
        let mut r = DataReader::new(store);
        let kind = string(&mut r)?;
        let parameters = r.read_json()?;
        let mut projectile = db.create(&kind, &parameters)?;
        projectile.source_entity = r.read_vlq_i64()?.try_into()?;
        projectile.track_source_entity = r.read_bool()?;
        projectile.initial_speed = float(&mut r)?;
        projectile.power_multiplier = float(&mut r)?;
        projectile.team = team(&mut r)?;
        r.finish()?;
        projectile.init_client_mirror(geometry);
        Ok(Self {
            projectile,
            movement: Movement::default(),
            valid: false,
            current: CurrentState::default(),
        })
    }
    pub fn apply(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut current = std::mem::take(&mut self.current);
        let mut next = self.clone();
        let mut reset = false;
        let force_count = next.projectile.config.physics_forces.len();
        let collision_count = next.projectile.config.physics_collisions.len();
        let flags = force_count + collision_count;
        current.read(bytes, |r, full| {
            if !full && !next.valid {
                bail!("client projectile needs a full baseline");
            }
            reset = full;
            group(r, full, flags + 3, |i, full, r| {
            if i < flags {
                let enabled = r.read_bool()?;
                let config = Arc::make_mut(&mut next.projectile.config);
                if i < force_count {
                    config.physics_forces[i].1 = enabled;
                } else {
                    config.physics_collisions[i - force_count].1 = enabled;
                }
            } else if i == flags {
                r.read_vlq_u64()?;
            } else if i == flags + 1 {
                next.movement.read(r, full, false)?;
            } else {
                let n = count(r, 4096)?;
                for _ in 0..n {
                    string(r)?;
                    string(r)?;
                }
            }
            Ok(())
            })
        })?;
        next.projectile.mc.position = [next.movement.position.x, next.movement.position.y];
        next.projectile.mc.velocity = [next.movement.velocity.x, next.movement.velocity.y];
        next.projectile.mc.rotation = next.movement.rotation;
        if reset {
            next.projectile.reset_client_travel_line();
        }
        next.valid = true;
        next.current = current;
        *self = next;
        Ok(())
    }
    /// The network state for a client that enters the World now.
    pub fn full_state(&self) -> Option<Vec<u8>> { self.current.full().filter(|_| self.valid) }
    pub fn invalidate(&mut self) {
        self.valid = false;
    }
    pub fn valid(&self) -> bool {
        self.valid
    }
    pub fn force_regions(&self) -> Vec<super::physics::force_regions::ForceRegion> {
        if self.valid {
            self.projectile.force_regions().collect()
        } else {
            Vec::new()
        }
    }
    pub fn tick(&mut self, dt: f32) {
        if self.valid {
            self.projectile.tick_client_mirror(dt);
        }
    }
    pub fn combatant(
        &self,
        id: i32,
        owner: u16,
        geometry: WorldGeometry,
    ) -> Result<Option<Combatant>> {
        if !self.valid {
            return Ok(None);
        }
        Ok(Some(Combatant {
            id,
            owner,
            master_only: self.projectile.master_only(),
            position: self.movement.position,
            team: self.projectile.team,
            meta_bound_box: self.projectile.bound_box(),
            hit_poly: None,
            shield_polys: Vec::new(),
            hittable: false,
            damage_sources: self.projectile.damage_sources(geometry)?,
        }))
    }
}

/// The server's slave of a client-mastered Vehicle (`clientEntityMode`
/// ClientMasterAllowed, e.g. the modular mech): a [`VehicleState`] built
/// from the `VehicleDatabase::netLoad` store and kept current from the
/// master's net state. It never runs the vehicle script or physics.
#[derive(Clone)]
pub struct ClientVehicle {
    pub name: String,
    pub state: crate::entity::vehicle::VehicleState,
    pub movement: Movement,
    animator: Vec<Skip>,
    valid: bool,
    current: CurrentState,
}
impl ClientVehicle {
    pub fn new(store: &[u8], root: &RustRoot) -> Result<Self> {
        use crate::entity::vehicle::{animation_config, VehicleState};
        let mut r = DataReader::new(store);
        let name = string(&mut r)?;
        let dynamic_config = r.read_json()?;
        r.finish()?;
        let state = VehicleState::create(root, &name, dynamic_config)?;
        let animator = animator_schema(&animation_config(root, &state.path, &state.base_config, &state.dynamic_config)?);
        Ok(Self { name, state, movement: Movement::default(), animator, valid: false, current: CurrentState::default() })
    }
    pub fn apply(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() { return Ok(()); }
        let mut current = std::mem::take(&mut self.current);
        let (mut state, mut movement) = (self.state.clone(), self.movement.clone());
        current.read(bytes, |r, full| {
            if !full && !self.valid { bail!("client vehicle needs a full baseline"); }
            state.read_net_state(r, full, &mut movement, &self.animator)
        })?;
        self.current = current;
        (self.state, self.movement) = (state, movement);
        self.valid = true;
        Ok(())
    }
    /// The network state for a client that enters the World now.
    pub fn full_state(&self) -> Option<Vec<u8>> { self.current.full().filter(|_| self.valid) }
    pub fn invalidate(&mut self) { self.valid = false; }
    pub fn valid(&self) -> bool { self.valid }

    /// `Vehicle::queryHit` / `hitPoly`: the replicated collision poly at the
    /// replicated position and rotation. Slave damage sources are never
    /// authoritative on the server, so none are reported.
    pub fn combatant(&self, id: i32, owner: u16) -> Option<Combatant> {
        if !self.valid { return None; }
        let mut poly = self.movement.poly.clone();
        poly.rotate(self.movement.rotation);
        Some(Combatant {
            id,
            owner,
            master_only: false,
            position: self.movement.position,
            team: self.state.damage_team,
            meta_bound_box: self.state.bound_box,
            hit_poly: Some(poly.translated(self.movement.position)),
            shield_polys: Vec::new(),
            hittable: true,
            damage_sources: Vec::new(),
        })
    }
}
