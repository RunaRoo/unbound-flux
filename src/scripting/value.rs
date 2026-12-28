use anyhow::{bail, Result};
use serde_json::Value as JsonValue;
use std::collections::BTreeMap;

/// Backend-neutral value used at the Lua/host boundary.
///
/// `Nil` and `JsonNull` are deliberately separate. Lua nil means absence (and
/// removes a table key), while explicit JSON null is a real serializable value.
/// Promise handles are opaque runtime values and cannot be serialized as JSON.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptValue {
    Nil,
    JsonNull,
    Boolean(bool),
    Integer(i64),
    Number(f64),
    String(String),
    Array(Vec<ScriptValue>),
    Object(BTreeMap<String, ScriptValue>),
    Promise(u64),
}

impl ScriptValue {
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Nil => "nil",
            Self::JsonNull => "json null",
            Self::Boolean(_) => "boolean",
            Self::Integer(_) => "integer",
            Self::Number(_) => "number",
            Self::String(_) => "string",
            Self::Array(_) => "array",
            Self::Object(_) => "object",
            Self::Promise(_) => "promise",
        }
    }

    pub fn display_string(&self) -> Result<String> {
        match self {
            Self::Nil => Ok("nil".into()),
            Self::JsonNull => Ok("null".into()),
            Self::Boolean(value) => Ok(value.to_string()),
            Self::Integer(value) => Ok(value.to_string()),
            Self::Number(value) => Ok(value.to_string()),
            Self::String(value) => Ok(value.clone()),
            Self::Array(_) | Self::Object(_) => {
                serde_json::to_string(&self.clone().into_json()?).map_err(Into::into)
            }
            Self::Promise(id) => Ok(format!("RpcPromise({id})")),
        }
    }

    pub fn from_json(value: JsonValue) -> Self {
        match value {
            JsonValue::Null => Self::JsonNull,
            JsonValue::Bool(value) => Self::Boolean(value),
            JsonValue::Number(value) => value
                .as_i64()
                .map(Self::Integer)
                .unwrap_or_else(|| Self::Number(value.as_f64().unwrap_or_default())),
            JsonValue::String(value) => Self::String(value),
            JsonValue::Array(values) => {
                Self::Array(values.into_iter().map(Self::from_json).collect())
            }
            JsonValue::Object(values) => Self::Object(
                values
                    .into_iter()
                    .map(|(key, value)| (key, Self::from_json(value)))
                    .collect(),
            ),
        }
    }

    pub fn into_json(self) -> Result<JsonValue> {
        match self {
            Self::Nil => bail!("Lua nil cannot be serialized as JSON; use explicit JsonNull"),
            Self::JsonNull => Ok(JsonValue::Null),
            Self::Boolean(value) => Ok(JsonValue::Bool(value)),
            Self::Integer(value) => Ok(JsonValue::Number(value.into())),
            Self::Number(value) => serde_json::Number::from_f64(value)
                .map(JsonValue::Number)
                .ok_or_else(|| anyhow::anyhow!("non-finite Lua number cannot be serialized as JSON")),
            Self::String(value) => Ok(JsonValue::String(value)),
            Self::Array(values) => values
                .into_iter()
                .map(Self::into_json)
                .collect::<Result<Vec<_>>>()
                .map(JsonValue::Array),
            Self::Object(values) => values
                .into_iter()
                .map(|(key, value)| Ok((key, value.into_json()?)))
                .collect::<Result<serde_json::Map<_, _>>>()
                .map(JsonValue::Object),
            Self::Promise(_) => bail!("Lua promise handles cannot be serialized as JSON"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ScriptValue;
    use serde_json::json;

    #[test]
    fn explicit_json_null_round_trips() {
        let input = json!({"values": [1, null, 3]});
        let script = ScriptValue::from_json(input.clone());
        assert_eq!(script.into_json().unwrap(), input);
    }

    #[test]
    fn nil_is_not_silently_converted_to_json_null() {
        assert!(ScriptValue::Nil.into_json().is_err());
    }

    #[test]
    fn promise_is_not_json() {
        assert!(ScriptValue::Promise(7).into_json().is_err());
    }
}
