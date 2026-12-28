use crate::game::{EntityId, Vec2, WorldId, WorldStep};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{future::Future, pin::Pin};

pub const AGENT_API_SCHEMA: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentSessionId(pub String);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentResetRequest {
    pub schema: u32,
    pub agent: AgentId,
    /// Scenario identifiers are high-level server configuration names, not
    /// asset paths or internal World constructors.
    pub scenario: String,
    pub seed: Option<u64>,
    pub observation: ObservationOptions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentResetResult {
    pub session: AgentSessionId,
    pub observation: AgentObservation,
    pub info: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentObserveRequest {
    pub schema: u32,
    pub session: AgentSessionId,
    pub expected_step: Option<WorldStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservationOptions {
    pub nearby_radius: f32,
    pub include_inventory: bool,
    pub include_objectives: bool,
    pub include_events: bool,
    pub visual_sensors: Vec<VisualSensorRequest>,
}

impl Default for ObservationOptions {
    fn default() -> Self {
        Self {
            nearby_radius: 32.0,
            include_inventory: true,
            include_objectives: true,
            include_events: true,
            visual_sensors: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisualSensorRequest {
    pub sensor: String,
    pub kind: VisualKind,
    pub width: u16,
    pub height: u16,
    pub encoding: VisualEncoding,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentObservation {
    pub schema: u32,
    pub agent: AgentId,
    pub session: AgentSessionId,
    pub step: WorldStep,
    pub world: WorldId,
    pub self_state: ControlledEntityObservation,
    pub nearby_entities: Vec<NearbyEntityObservation>,
    pub inventory: InventoryObservation,
    pub objectives: Vec<ObjectiveObservation>,
    pub legal_actions: Vec<ActionKind>,
    pub events: Vec<AgentEvent>,
    /// Optional and explicitly requested. Structured observations are the
    /// default because they are cheaper and deterministic.
    pub visual: Vec<VisualObservation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlledEntityObservation {
    pub entity_id: EntityId,
    pub position: Vec2<f32>,
    pub velocity: Vec2<f32>,
    pub facing: i8,
    pub health_fraction: f32,
    pub energy_fraction: f32,
    pub grounded: bool,
    pub environment_tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NearbyEntityObservation {
    pub entity_id: EntityId,
    pub kind: String,
    pub relative_position: Vec2<f32>,
    pub relative_velocity: Vec2<f32>,
    pub disposition: EntityDisposition,
    pub interactable: bool,
    pub visible: bool,
    pub summary: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityDisposition {
    SelfEntity,
    Friendly,
    Neutral,
    Hostile,
    Unknown,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InventoryObservation {
    pub selected_slot: Option<u32>,
    pub currencies: Vec<CurrencyObservation>,
    pub items: Vec<ItemObservation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurrencyObservation {
    pub name: String,
    pub amount: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemObservation {
    pub slot: String,
    pub name: String,
    pub count: u32,
    pub tags: Vec<String>,
    pub usable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectiveObservation {
    pub id: String,
    pub description: String,
    pub progress: Option<f32>,
    pub completed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentEvent {
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Move,
    Jump,
    Interact,
    Aim,
    UseItem,
    SelectItem,
    Chat,
    Wait,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AgentAction {
    Move { direction: f32, duration_steps: u16 },
    Jump { hold_steps: u16 },
    Interact { entity_id: EntityId },
    Aim { relative_target: Vec2<f32> },
    UseItem { slot: String, relative_target: Option<Vec2<f32>> },
    SelectItem { slot: String },
    Chat { text: String },
    Wait { steps: u16 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStepRequest {
    pub schema: u32,
    pub session: AgentSessionId,
    pub expected_step: WorldStep,
    pub actions: Vec<AgentAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStepResult {
    pub accepted: bool,
    pub applied_at: WorldStep,
    pub observation: AgentObservation,
    pub reward: Option<f32>,
    pub terminated: bool,
    pub truncated: bool,
    pub info: Value,
}

/// Simultaneous multi-agent input avoids ordering bias from submitting one
/// agent at a time. The Universe/session layer will commit the batch at one
/// deterministic World step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MultiAgentStepRequest {
    pub schema: u32,
    pub expected_step: WorldStep,
    pub agents: Vec<AgentStepRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MultiAgentStepResult {
    pub applied_at: WorldStep,
    pub agents: Vec<AgentStepResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisualObservation {
    pub sensor: String,
    pub kind: VisualKind,
    pub width: u16,
    pub height: u16,
    pub channels: u8,
    pub encoding: VisualEncoding,
    pub frame_step: WorldStep,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualKind {
    Rgb,
    Grayscale,
    Semantic,
    Depth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualEncoding {
    Raw,
    Png,
    Zstd,
}

pub type AgentFuture<'a, T> =
    Pin<Box<dyn Future<Output = anyhow::Result<T>> + Send + 'a>>;

/// High-level asynchronous boundary implemented later by the Universe/session
/// layer. It is intentionally not a World trait and cannot expose mutable
/// engine objects, tile stores, or packet buffers.
pub trait AgentGateway: Send + Sync {
    fn reset<'a>(&'a self, request: AgentResetRequest) -> AgentFuture<'a, AgentResetResult>;
    fn observe<'a>(&'a self, request: AgentObserveRequest) -> AgentFuture<'a, AgentObservation>;
    fn step<'a>(&'a self, request: AgentStepRequest) -> AgentFuture<'a, AgentStepResult>;
    fn step_many<'a>(
        &'a self,
        request: MultiAgentStepRequest,
    ) -> AgentFuture<'a, MultiAgentStepResult>;
    fn close<'a>(&'a self, session: &'a AgentSessionId) -> AgentFuture<'a, ()>;
}
