mod arguments;
mod handlers;

use crate::{
    starbound_lua::gameplay::{
        context::ModCallContext,
        types::{ModApiError, ModApiErrorKind, ScriptContextKind},
    },
    scripting::value::ScriptValue,
    starbound_lua::dialect::LuaApiDialect,
};
use std::collections::BTreeMap;

pub use arguments::Arguments;

pub type ContextApiHandler = for<'a> fn(
    &mut ModCallContext<'a>,
    &[ScriptValue],
) -> Result<ScriptValue, ModApiError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextApiMutation {
    ReadOnly,
    ScriptState,
    World,
    Universe,
}

#[derive(Debug, Clone, Copy)]
pub struct ContextApiFunction {
    pub namespace: &'static str,
    pub name: &'static str,
    pub min_arguments: usize,
    pub max_arguments: usize,
    pub mutation: ContextApiMutation,
    pub returns_promise: bool,
    pub contexts: &'static [ScriptContextKind],
    pub dialects: &'static [LuaApiDialect],
    pub handler: ContextApiHandler,
}

impl ContextApiFunction {
    pub fn qualified_name(self) -> String {
        format!("{}.{}", self.namespace, self.name)
    }
}

#[derive(Debug, Clone)]
pub struct ContextApiRegistry {
    functions: BTreeMap<String, ContextApiFunction>,
}

impl Default for ContextApiRegistry {
    fn default() -> Self {
        Self::standard()
    }
}

impl ContextApiRegistry {
    pub fn standard() -> Self {
        let mut functions = BTreeMap::new();
        for function in handlers::STANDARD_FUNCTIONS {
            let previous = functions.insert(function.qualified_name(), *function);
            debug_assert!(previous.is_none(), "duplicate Starbound context API function");
        }
        Self { functions }
    }

    pub fn len(&self) -> usize {
        self.functions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.functions.is_empty()
    }

    pub fn functions(&self) -> impl Iterator<Item = &ContextApiFunction> {
        self.functions.values()
    }

    pub fn get(&self, qualified_name: &str) -> Option<&ContextApiFunction> {
        self.functions.get(qualified_name)
    }

    pub fn dispatch(
        &self,
        qualified_name: &str,
        context: &mut ModCallContext<'_>,
        arguments: &[ScriptValue],
    ) -> Result<ScriptValue, ModApiError> {
        let subject = format!(
            "asset={} context={} entity={:?}",
            context.identity.asset_path,
            context.identity.context.name(),
            context.identity.entity_id,
        );
        let mut callback = crate::diagnostics::callback_scope(
            "modapi",
            qualified_name,
            subject,
        );
        let result = (|| {
        let function = self.functions.get(qualified_name).ok_or_else(|| {
            ModApiError::new(
                ModApiErrorKind::UnknownFunction,
                format!("unknown Starbound context API function '{qualified_name}'"),
            )
        })?;

        if arguments.len() < function.min_arguments || arguments.len() > function.max_arguments {
            return Err(ModApiError::invalid_argument(format!(
                "{} expects {}..={} arguments, got {}",
                qualified_name,
                function.min_arguments,
                function.max_arguments,
                arguments.len()
            )));
        }

        if !function.contexts.is_empty() && !function.contexts.contains(&context.identity.context) {
            return Err(ModApiError::new(
                ModApiErrorKind::InvalidContext,
                format!(
                    "{} is not available in {} scripts",
                    qualified_name,
                    context.identity.context.name()
                ),
            ));
        }

        if !function.dialects.is_empty()
            && !function.dialects.contains(&context.api_contract.resolved)
        {
            return Err(ModApiError::new(
                ModApiErrorKind::UnsupportedProfile,
                format!(
                    "{} is unavailable in Starbound Lua dialect {}",
                    qualified_name,
                    context.api_contract.dialect_name()
                ),
            ));
        }

        // The audited dialect manifest is authoritative for public Starbound
        // namespaces. This prevents a handler added for OpenSB/xSB from
        // accidentally leaking into Vanilla merely because it was registered
        // in the backend-neutral host table. Internal lifecycle namespaces
        // such as `script` are intentionally outside this filter.
        if context.api_contract.is_audited_namespace(function.namespace)
            && !context
                .api_contract
                .supports_callback(function.namespace, function.name)
        {
            return Err(ModApiError::new(
                ModApiErrorKind::UnsupportedProfile,
                format!(
                    "{} is not registered by audited Starbound Lua dialect {}",
                    qualified_name,
                    context.api_contract.dialect_name()
                ),
            ));
        }

        (function.handler)(context, arguments)
        })();
        match &result {
            Ok(value) => callback.finish(
                "ok",
                Some(format!("arguments={} return={}", arguments.len(), value.type_name())),
            ),
            Err(error) => {
                let message = format!("{} {}", error.code(), error);
                crate::starbound_lua::gameplay::report::record_error(
                    crate::starbound_lua::gameplay::report::classify_error(&message),
                    context.identity.context.name(),
                    &context.identity.asset_path,
                    &message,
                );
                callback.finish_error(message);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::starbound_lua::gameplay::{
        context::ModScriptState,
        host::{ModHostServicesMut, ModLogHost, RootHost, UniverseHost, WorldHost},
        types::{EntityTarget, ModLogLevel, PromiseId, ScriptIdentity, Vec2F, WorldId},
    };
    use crate::starbound_lua::dialect::{LuaApiContract, LuaApiDialect};
    use serde_json::{json, Value as JsonValue};
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Root;

    impl RootHost for Root {
        fn asset_exists(&self, path: &str) -> Result<bool, ModApiError> {
            Ok(path == "/known.config")
        }

        fn asset_json(&self, path: &str) -> Result<JsonValue, ModApiError> {
            Ok(json!({"path": path}))
        }

        fn item_config(
            &self,
            descriptor: &JsonValue,
            level: Option<f64>,
            seed: Option<u64>,
        ) -> Result<JsonValue, ModApiError> {
            Ok(json!({"descriptor": descriptor, "level": level, "seed": seed}))
        }
    }

    struct Log;

    impl ModLogHost for Log {
        fn log(&self, _level: ModLogLevel, _script: &str, _message: &str) {}
    }

    struct World {
        id: WorldId,
        properties: BTreeMap<String, JsonValue>,
        messages: usize,
    }

    impl WorldHost for World {
        fn world_id(&self) -> &WorldId {
            &self.id
        }

        fn entity_exists(&self, target: &EntityTarget) -> Result<bool, ModApiError> {
            Ok(matches!(target, EntityTarget::Id(7)))
        }

        fn entity_position(&self, target: &EntityTarget) -> Result<Option<Vec2F>, ModApiError> {
            Ok(matches!(target, EntityTarget::Id(7)).then(|| Vec2F::new(3.0, 4.0)))
        }

        fn entity_type(&self, target: &EntityTarget) -> Result<Option<String>, ModApiError> {
            Ok(matches!(target, EntityTarget::Id(7)).then(|| "player".to_owned()))
        }

        fn get_property(&self, name: &str) -> Result<Option<JsonValue>, ModApiError> {
            Ok(self.properties.get(name).cloned())
        }

        fn set_property(
            &mut self,
            name: &str,
            value: Option<JsonValue>,
        ) -> Result<(), ModApiError> {
            match value {
                Some(value) => {
                    self.properties.insert(name.to_owned(), value);
                }
                None => {
                    self.properties.remove(name);
                }
            }
            Ok(())
        }

        fn send_entity_message(
            &mut self,
            _target: EntityTarget,
            _message: &str,
            _arguments: Vec<ScriptValue>,
        ) -> Result<PromiseId, ModApiError> {
            self.messages += 1;
            Ok(PromiseId(self.messages as u64))
        }
    }

    struct Universe;

    impl UniverseHost for Universe {
        fn server_uuid(&self) -> Result<String, ModApiError> {
            Ok("server-test".into())
        }

        fn active_worlds(&self) -> Result<Vec<WorldId>, ModApiError> {
            Ok(vec![WorldId::new("CelestialWorld:test")])
        }
    }

    #[test]
    fn standard_registry_has_unique_qualified_names() {
        let registry = ContextApiRegistry::standard();
        assert!(registry.len() >= 15);
        assert_eq!(registry.len(), registry.functions().count());
    }

    #[test]
    fn world_handlers_use_typed_host_contract() {
        let registry = ContextApiRegistry::standard();
        let root = Root;
        let log = Log;
        let universe = Universe;
        let mut world = World {
            id: WorldId::new("CelestialWorld:test"),
            properties: BTreeMap::new(),
            messages: 0,
        };
        let mut identity = ScriptIdentity::new("/objects/test.lua", ScriptContextKind::Object);
        identity.entity_id = Some(7);
        let mut state = ModScriptState::default();
        let api_contract = LuaApiContract::resolve(LuaApiDialect::Vanilla);
        let services = ModHostServicesMut::new(&root, &log)
            .with_world(&mut world)
            .with_universe(&universe);
        let mut context = ModCallContext {
            identity: &identity,
            api_contract,
            state: &mut state,
            services,
        };

        assert_eq!(
            registry
                .dispatch("world.entityPosition", &mut context, &[ScriptValue::Integer(7)])
                .unwrap(),
            ScriptValue::Array(vec![ScriptValue::Number(3.0), ScriptValue::Number(4.0)])
        );
        assert_eq!(
            registry
                .dispatch(
                    "world.sendEntityMessage",
                    &mut context,
                    &[
                        ScriptValue::Integer(7),
                        ScriptValue::String("ping".into()),
                        ScriptValue::JsonNull,
                    ],
                )
                .unwrap(),
            ScriptValue::Promise(1)
        );
    }
}
