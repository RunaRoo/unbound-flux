use super::{Arguments, ContextApiFunction, ContextApiMutation};
use crate::{
    starbound_lua::gameplay::{
        context::ModCallContext,
        types::{EntityTarget, ModApiError, ModApiErrorKind, ScriptContextKind},
    },
    scripting::value::ScriptValue,
};

const ALL_CONTEXTS: &[ScriptContextKind] = &[];
const ENTITY_CONTEXTS: &[ScriptContextKind] = &[
    ScriptContextKind::Player,
    ScriptContextKind::Npc,
    ScriptContextKind::Monster,
    ScriptContextKind::Object,
    ScriptContextKind::Projectile,
    ScriptContextKind::Vehicle,
    ScriptContextKind::Stagehand,
    ScriptContextKind::ActiveItem,
];
const PLAYER_CONTEXTS: &[ScriptContextKind] = &[ScriptContextKind::Player];
const ALL_DIALECTS: &[crate::starbound_lua::dialect::LuaApiDialect] = &[];

macro_rules! api {
    ($namespace:literal, $name:literal, $min:expr, $max:expr, $mutation:expr, $promise:expr, $contexts:expr, $handler:ident) => {
        ContextApiFunction {
            namespace: $namespace,
            name: $name,
            min_arguments: $min,
            max_arguments: $max,
            mutation: $mutation,
            returns_promise: $promise,
            contexts: $contexts,
            dialects: ALL_DIALECTS,
            handler: $handler,
        }
    };
}

pub static STANDARD_FUNCTIONS: &[ContextApiFunction] = &[
    api!("config", "getParameter", 1, 2, ContextApiMutation::ReadOnly, false, ALL_CONTEXTS, config_get_parameter),
    api!("script", "updateDt", 0, 0, ContextApiMutation::ReadOnly, false, ALL_CONTEXTS, script_update_dt),
    api!("script", "setUpdateDelta", 1, 1, ContextApiMutation::ScriptState, false, ALL_CONTEXTS, script_set_update_delta),
    api!("world", "entityExists", 1, 1, ContextApiMutation::ReadOnly, false, ALL_CONTEXTS, world_entity_exists),
    api!("world", "entityPosition", 1, 1, ContextApiMutation::ReadOnly, false, ALL_CONTEXTS, world_entity_position),
    api!("world", "entityType", 1, 1, ContextApiMutation::ReadOnly, false, ALL_CONTEXTS, world_entity_type),
    api!("world", "getProperty", 1, 2, ContextApiMutation::ReadOnly, false, ALL_CONTEXTS, world_get_property),
    api!("world", "setProperty", 2, 2, ContextApiMutation::World, false, ALL_CONTEXTS, world_set_property),
    api!("world", "sendEntityMessage", 2, 64, ContextApiMutation::World, true, ALL_CONTEXTS, world_send_entity_message),
    api!("entity", "id", 0, 0, ContextApiMutation::ReadOnly, false, ENTITY_CONTEXTS, entity_id),
    api!("entity", "uniqueId", 0, 0, ContextApiMutation::ReadOnly, false, ENTITY_CONTEXTS, entity_unique_id),
    api!("entity", "position", 0, 0, ContextApiMutation::ReadOnly, false, ENTITY_CONTEXTS, entity_position),
    api!("player", "id", 0, 0, ContextApiMutation::ReadOnly, false, PLAYER_CONTEXTS, player_id),
    api!("player", "uniqueId", 0, 0, ContextApiMutation::ReadOnly, false, PLAYER_CONTEXTS, player_unique_id),
    api!("player", "serverUuid", 0, 0, ContextApiMutation::ReadOnly, false, PLAYER_CONTEXTS, player_server_uuid),
];

fn config_get_parameter(
    context: &mut ModCallContext<'_>,
    arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    let args = Arguments::new(arguments);
    let key = args.string(0)?;
    let default = args.optional(1).cloned().unwrap_or(ScriptValue::JsonNull);
    Ok(context
        .state
        .config
        .as_object()
        .and_then(|object| object.get(key))
        .cloned()
        .map(ScriptValue::from_json)
        .unwrap_or(default))
}

fn script_update_dt(
    context: &mut ModCallContext<'_>,
    _arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    Ok(ScriptValue::Number(context.update_dt()))
}

fn script_set_update_delta(
    context: &mut ModCallContext<'_>,
    arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    let value = Arguments::new(arguments).integer(0)?;
    if value < 0 {
        return Err(ModApiError::invalid_argument(
            "script.setUpdateDelta requires a non-negative integer",
        ));
    }
    context.state.update_delta = value as u64;
    Ok(ScriptValue::Nil)
}

fn world_entity_exists(
    context: &mut ModCallContext<'_>,
    arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    let target = entity_id_argument(arguments, 0)?;
    let world = context
        .services
        .world
        .as_deref()
        .ok_or_else(|| ModApiError::missing_service("world"))?;
    Ok(ScriptValue::Boolean(world.entity_exists(&target)?))
}

fn world_entity_position(
    context: &mut ModCallContext<'_>,
    arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    let target = entity_id_argument(arguments, 0)?;
    let world = context
        .services
        .world
        .as_deref()
        .ok_or_else(|| ModApiError::missing_service("world"))?;
    Ok(world
        .entity_position(&target)?
        .map(|position| position.into_script_value())
        .unwrap_or(ScriptValue::Nil))
}

fn world_entity_type(
    context: &mut ModCallContext<'_>,
    arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    let target = entity_id_argument(arguments, 0)?;
    let world = context
        .services
        .world
        .as_deref()
        .ok_or_else(|| ModApiError::missing_service("world"))?;
    Ok(world
        .entity_type(&target)?
        .map(ScriptValue::String)
        .unwrap_or(ScriptValue::Nil))
}

fn world_get_property(
    context: &mut ModCallContext<'_>,
    arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    let args = Arguments::new(arguments);
    let name = args.string(0)?;
    let default = args.optional(1).cloned().unwrap_or(ScriptValue::JsonNull);
    let world = context
        .services
        .world
        .as_deref()
        .ok_or_else(|| ModApiError::missing_service("world"))?;
    Ok(world
        .get_property(name)?
        .map(ScriptValue::from_json)
        .unwrap_or(default))
}

fn world_set_property(
    context: &mut ModCallContext<'_>,
    arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    let args = Arguments::new(arguments);
    let name = args.string(0)?.to_owned();
    let value = args.value(1)?.clone().into_json().map_err(json_argument_error)?;
    let world = context
        .services
        .world
        .as_deref_mut()
        .ok_or_else(|| ModApiError::missing_service("world"))?;
    world.set_property(&name, Some(value))?;
    Ok(ScriptValue::Nil)
}

fn world_send_entity_message(
    context: &mut ModCallContext<'_>,
    arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    let args = Arguments::new(arguments);
    let target = args.entity_target(0)?;
    let message = args.string(1)?.to_owned();
    let payload = arguments[2..].to_vec();
    let world = context
        .services
        .world
        .as_deref_mut()
        .ok_or_else(|| ModApiError::missing_service("world"))?;
    let promise = world.send_entity_message(target, &message, payload)?;
    Ok(ScriptValue::Promise(promise.0))
}

fn entity_id(
    context: &mut ModCallContext<'_>,
    _arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    context
        .identity
        .entity_id
        .map(|id| ScriptValue::Integer(id as i64))
        .ok_or_else(|| missing_identity("entity id"))
}

fn entity_unique_id(
    context: &mut ModCallContext<'_>,
    _arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    Ok(context
        .identity
        .unique_id
        .clone()
        .map(ScriptValue::String)
        .unwrap_or(ScriptValue::Nil))
}

fn entity_position(
    context: &mut ModCallContext<'_>,
    _arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    let entity_id = context.identity.entity_id.ok_or_else(|| missing_identity("entity id"))?;
    let world = context
        .services
        .world
        .as_deref()
        .ok_or_else(|| ModApiError::missing_service("world"))?;
    Ok(world
        .entity_position(&EntityTarget::Id(entity_id))?
        .map(|position| position.into_script_value())
        .unwrap_or(ScriptValue::Nil))
}

fn player_id(
    context: &mut ModCallContext<'_>,
    arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    entity_id(context, arguments)
}

fn player_unique_id(
    context: &mut ModCallContext<'_>,
    arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    entity_unique_id(context, arguments)
}

fn player_server_uuid(
    context: &mut ModCallContext<'_>,
    _arguments: &[ScriptValue],
) -> Result<ScriptValue, ModApiError> {
    let universe = context
        .services
        .universe
        .ok_or_else(|| ModApiError::missing_service("universe"))?;
    Ok(ScriptValue::String(universe.server_uuid()?))
}

fn entity_id_argument(arguments: &[ScriptValue], index: usize) -> Result<EntityTarget, ModApiError> {
    Ok(EntityTarget::Id(Arguments::new(arguments).integer(index)?))
}

fn missing_identity(value: &str) -> ModApiError {
    ModApiError::new(
        ModApiErrorKind::InvalidContext,
        format!("script context has no {value}"),
    )
}

fn json_argument_error(error: anyhow::Error) -> ModApiError {
    ModApiError::invalid_argument(error.to_string())
}


