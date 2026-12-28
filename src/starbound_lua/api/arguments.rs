use crate::{
    starbound_lua::gameplay::types::{EntityTarget, ModApiError, Vec2F},
    scripting::value::ScriptValue,
};

pub struct Arguments<'a> {
    values: &'a [ScriptValue],
}

impl<'a> Arguments<'a> {
    pub const fn new(values: &'a [ScriptValue]) -> Self {
        Self { values }
    }

    pub fn value(&self, index: usize) -> Result<&'a ScriptValue, ModApiError> {
        self.values.get(index).ok_or_else(|| {
            ModApiError::invalid_argument(format!("missing argument {}", index + 1))
        })
    }

    pub fn optional(&self, index: usize) -> Option<&'a ScriptValue> {
        match self.values.get(index) {
            Some(ScriptValue::Nil) | None => None,
            value => value,
        }
    }

    pub fn string(&self, index: usize) -> Result<&'a str, ModApiError> {
        match self.value(index)? {
            ScriptValue::String(value) => Ok(value),
            value => Err(type_error(index, "string", value)),
        }
    }

    pub fn boolean(&self, index: usize) -> Result<bool, ModApiError> {
        match self.value(index)? {
            ScriptValue::Boolean(value) => Ok(*value),
            value => Err(type_error(index, "boolean", value)),
        }
    }

    pub fn integer(&self, index: usize) -> Result<i64, ModApiError> {
        match self.value(index)? {
            ScriptValue::Integer(value) => Ok(*value),
            value => Err(type_error(index, "integer", value)),
        }
    }

    pub fn number(&self, index: usize) -> Result<f64, ModApiError> {
        match self.value(index)? {
            ScriptValue::Integer(value) => Ok(*value as f64),
            ScriptValue::Number(value) => Ok(*value),
            value => Err(type_error(index, "number", value)),
        }
    }

    pub fn entity_target(&self, index: usize) -> Result<EntityTarget, ModApiError> {
        match self.value(index)? {
            ScriptValue::Integer(value) => Ok(EntityTarget::Id(*value)),
            ScriptValue::String(value) => Ok(EntityTarget::UniqueId(value.clone())),
            value => Err(type_error(index, "entity id or unique id", value)),
        }
    }

    pub fn vec2(&self, index: usize) -> Result<Vec2F, ModApiError> {
        match self.value(index)? {
            ScriptValue::Array(values) if values.len() == 2 => {
                let nested = Arguments::new(values);
                Ok(Vec2F::new(nested.number(0)?, nested.number(1)?))
            }
            value => Err(type_error(index, "two-number array", value)),
        }
    }
}

fn type_error(index: usize, expected: &str, actual: &ScriptValue) -> ModApiError {
    ModApiError::invalid_argument(format!(
        "argument {} expected {expected}, got {}",
        index + 1,
        actual.type_name()
    ))
}
