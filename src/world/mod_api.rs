use crate::{
    starbound_lua::gameplay::{
        host::WorldHost,
        types::{
            EntityTarget, ModApiError, ModApiErrorKind, PromiseId, Vec2F,
            WorldId as ModWorldId,
        },
    },
    scripting::value::ScriptValue,
    world::w2::{canonical_world_key, W2Services},
};
use serde_json::Value as JsonValue;

/// ModAPI adapter backed by the single-owner Rust World actor.
///
/// The adapter deliberately exposes only state that Flux decodes exactly.
/// Player position and entity messaging remain unavailable while Player net
/// state is still retained as opaque Vanilla-compatible bytes.
#[derive(Clone)]
pub struct RustWorldModHost {
    services: W2Services,
    world: ModWorldId,
}

impl RustWorldModHost {
    pub fn new(services: W2Services, world: &str) -> Result<Self, ModApiError> {
        let world = canonical_world_key(world).map_err(internal_error)?;
        services.world_info(&world).map_err(internal_error)?;
        Ok(Self {
            services,
            world: ModWorldId::new(world),
        })
    }

    fn numeric_target(target: &EntityTarget) -> Result<i32, ModApiError> {
        match target {
            EntityTarget::Id(value) => i32::try_from(*value).map_err(|_| {
                ModApiError::invalid_argument(format!(
                    "entity id {value} is outside Starbound's signed 32-bit entity range"
                ))
            }),
            EntityTarget::UniqueId(value) => Err(ModApiError::new(
                ModApiErrorKind::MissingService,
                format!(
                    "unique entity id lookup for '{value}' is unavailable until the Rust unique-id index is consumed"
                ),
            )),
        }
    }
}

impl WorldHost for RustWorldModHost {
    fn world_id(&self) -> &ModWorldId {
        &self.world
    }

    fn entity_exists(&self, target: &EntityTarget) -> Result<bool, ModApiError> {
        let entity_id = Self::numeric_target(target)?;
        self.services
            .entity_type(self.world.as_str(), entity_id)
            .map(|value| value.is_some())
            .map_err(internal_error)
    }

    fn entity_position(&self, target: &EntityTarget) -> Result<Option<Vec2F>, ModApiError> {
        let entity_id = Self::numeric_target(target)?;
        let entity_type = self
            .services
            .entity_type(self.world.as_str(), entity_id)
            .map_err(internal_error)?;
        if entity_type.is_none() {
            return Ok(None);
        }
        Err(ModApiError::new(
            ModApiErrorKind::MissingService,
            "Rust entity position decoding is unavailable until the exact Player/entity net-state schema is consumed",
        ))
    }

    fn entity_type(&self, target: &EntityTarget) -> Result<Option<String>, ModApiError> {
        let entity_id = Self::numeric_target(target)?;
        self.services
            .entity_type(self.world.as_str(), entity_id)
            .map(|value| value.map(|kind| kind.name().to_owned()))
            .map_err(internal_error)
    }

    fn get_property(&self, name: &str) -> Result<Option<JsonValue>, ModApiError> {
        self.services
            .world_snapshot(self.world.as_str())
            .map(|snapshot| snapshot.properties.get(name).cloned())
            .map_err(internal_error)
    }

    fn set_property(&mut self, name: &str, value: Option<JsonValue>) -> Result<(), ModApiError> {
        match value {
            Some(value) => self
                .services
                .set_world_property(self.world.as_str(), name.to_owned(), value)
                .map(|_| ())
                .map_err(internal_error),
            None => self
                .services
                .remove_world_property(self.world.as_str(), name.to_owned())
                .map(|_| ())
                .map_err(internal_error),
        }
    }

    fn send_entity_message(
        &mut self,
        _target: EntityTarget,
        _message: &str,
        _arguments: Vec<ScriptValue>,
    ) -> Result<PromiseId, ModApiError> {
        Err(ModApiError::new(
            ModApiErrorKind::MissingService,
            "Rust entity messaging is unavailable until the entity script/message dispatcher is consumed",
        ))
    }
}

fn internal_error(error: anyhow::Error) -> ModApiError {
    ModApiError::new(ModApiErrorKind::Internal, format!("Rust World host failed: {error:#}"))
}
