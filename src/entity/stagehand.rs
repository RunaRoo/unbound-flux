//! Vanilla `Stagehand`: an invisible, scripted, persistent server
//! entity. Config is the merged `.stagehand` type config
//! (`StagehandDatabase::createStagehand`), kept as `ServerEntity::parameters`.
//!
//! Net state (`NetElementTopGroup`): NetElementFloat x, NetElementFloat y,
//! NetElementData<Maybe<String>> uniqueId. Net store: DataStream Json(config).

use super::model::{EntityTransform, EntityVitals, ServerEntity, ServerEntityClass, ServerEntitySpec};
use super::net_state::{bytes, float, NetState};
use crate::entity::database::EntityDatabases;
use crate::game::Vec2;
use crate::gameplay_lua::EntityScriptSpec;
use crate::network::protocol::data_stream::DataWriter;
use crate::starbound_lua::gameplay::types::ScriptContextKind;
use anyhow::{Context, Result};
use serde_json::Value as JsonValue;
use std::sync::Arc;

#[derive(Debug, Clone, Default)]
pub struct StagehandState {
    /// `m_dead`, set by `stagehand.die`; `shouldDestroy`.
    pub dead: bool,
    /// `m_boundBox` (broadcastArea or [-5,-5,5,5]).
    pub bound_box: [f32; 4],
    pub last_wire: Option<Arc<NetState>>,
}

fn rect(v: &JsonValue) -> Option<[f32; 4]> {
    let a = v.as_array()?;
    if a.len() != 4 { return None; }
    let mut r = [0.0; 4];
    for (i, n) in a.iter().enumerate() { r[i] = n.as_f64()? as f32; }
    Some(r)
}

/// `Stagehand(Json)` + `readConfig`; `position` (spawnStagehand) overrides
/// the config position as `setPosition` does after construction.
pub fn spawn_spec(databases: &EntityDatabases, config: JsonValue, position: Option<Vec2<f32>>) -> Result<(ServerEntitySpec, StagehandState, JsonValue)> {
    let type_name = config.get("type").and_then(JsonValue::as_str).context("stagehand config requires 'type'")?.to_owned();
    let configured = config.get("position").and_then(|p| {
        let a = p.as_array()?;
        Some(Vec2::new(a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32))
    });
    let position = position.or(configured).unwrap_or(Vec2::new(0.0, 0.0));
    let bound_box = config.get("broadcastArea").and_then(rect)
        .filter(|r| r[2] - r[0] >= 0.0 && r[3] - r[1] >= 0.0)
        .unwrap_or([-5.0, -5.0, 5.0, 5.0]);
    let scripts: Vec<String> = config.get("scripts").and_then(JsonValue::as_array)
        .map(|a| a.iter().filter_map(JsonValue::as_str).map(str::to_owned).collect()).unwrap_or_default();
    let scripted = config.get("scripts").is_some();
    let storage = config.get("scriptStorage").filter(|s| s.is_object()).cloned().unwrap_or(JsonValue::Null);
    let delta = config.get("scriptDelta").and_then(JsonValue::as_u64).unwrap_or(5) as u32;
    let keep_alive = config.get("keepAlive").and_then(JsonValue::as_bool).unwrap_or(false);
    let unique_id = config.get("uniqueId").and_then(JsonValue::as_str).map(str::to_owned);
    let config = Arc::new(config);
    let (body, movement) = databases.stagehand_body().clone();
    let spec = ServerEntitySpec {
        class: ServerEntityClass::Stagehand,
        archetype: Arc::from(type_name.as_str()),
        parameters: config.clone(),
        seed: 0,
        unique_id,
        transform: EntityTransform { position, velocity: Vec2::new(0.0, 0.0), facing: 1 },
        body,
        movement,
        status: Default::default(),
        script: (scripted && !scripts.is_empty()).then(|| EntityScriptSpec {
            context: ScriptContextKind::Stagehand,
            scripts: Arc::from(scripts),
            config: config.clone(),
            parameters: config.clone(),
            initial_update_delta: delta.max(1),
        }),
        vitals: EntityVitals { health: 1.0, maximum_health: 1.0, invulnerable: true },
        // Stagehand(): setPersistent(true).
        persistent: true,
        keep_alive,
        activation_radius: 32.0,
        background_tick_interval: 60,
        brain: super::ai::EntityBrain::new(super::ai::BrainKind::Stationary, position, Default::default()),
    };
    Ok((spec, StagehandState { dead: false, bound_box, last_wire: None }, storage))
}

/// `writeNetState`: x, y, uniqueId.
pub fn state(entity: &ServerEntity) -> NetState {
    NetState::Group(vec![
        float(entity.transform.position.x),
        float(entity.transform.position.y),
        NetState::scalar(bytes(|w| match entity.unique_id.as_deref() {
            Some(id) => { w.write_bool(true); w.write_string(id); }
            None => w.write_bool(false),
        })),
    ])
}

/// `netStore`: DataStreamBuffer::serialize(m_config).
pub fn net_store(entity: &ServerEntity) -> Result<Vec<u8>> {
    let mut w = DataWriter::new();
    w.write_json(entity.parameters.as_ref())?;
    Ok(w.into_inner())
}

/// `diskStore`: config + position + uniqueId (+ scriptStorage when scripted).
pub fn disk_store(entity: &ServerEntity) -> JsonValue {
    let mut config = entity.parameters.as_ref().clone();
    if let Some(o) = config.as_object_mut() {
        o.insert("position".into(), serde_json::json!([entity.transform.position.x, entity.transform.position.y]));
        o.insert("uniqueId".into(), entity.unique_id.clone().map(JsonValue::String).unwrap_or(JsonValue::Null));
        if entity.parameters.get("scripts").is_some() {
            let storage = if entity.script_storage.is_object() { entity.script_storage.clone() } else { serde_json::json!({}) };
            o.insert("scriptStorage".into(), storage);
        }
    }
    config
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stagehand_net_state_layout() {
        let s = NetState::Group(vec![float(1.0), float(2.0), NetState::scalar(vec![0])]);
        let mut expected = vec![1];
        expected.extend(1.0f32.to_be_bytes());
        expected.extend(2.0f32.to_be_bytes());
        expected.push(0);
        assert_eq!(s.full(), expected);
    }
}
