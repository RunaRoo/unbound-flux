//! Starbound-compatible typed accessors for parsed asset JSON.
//!
//! `serde_json` deliberately preserves whether a number was written as an
//! integer (`1`) or a floating value (`1.0`). Vanilla does the same in
//! `Star::Json`, but its typed accessors accept both numeric variants. Flux
//! therefore keeps the original JSON representation and performs conversion
//! only when a compiler/runtime asks for a concrete type.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{Number, Value};

/// Convert a Serde integer token to the signed 64-bit payload used by
/// Vanilla `Star::Json` on the wire. Native constructors accepting unsigned
/// integers cast them into the internal `int64_t` slot, preserving all 64 bits
/// through two's-complement representation. A later `toUInt()` cast restores
/// the original unsigned value.
///
/// Floating-point tokens return `None` and must use the JSON Float wire type.
pub fn starbound_wire_json_int(number: &Number) -> Option<i64> {
    number
        .as_i64()
        .or_else(|| number.as_u64().map(|value| value as i64))
}

/// Vanilla `Json::toUInt`: an Int is cast to `uint64_t`
/// (a negative seed keeps its 64-bit pattern), a Float is truncated, any other
/// type is an error.
pub fn star_uint_cast(value: &Value) -> Result<u64> {
    let number = value.as_number()
        .ok_or_else(|| anyhow!("Improper conversion to unsigned int from {}", type_name(value)))?;
    if let Some(unsigned) = number.as_u64() { return Ok(unsigned); }
    if let Some(signed) = number.as_i64() { return Ok(signed as u64); }
    Ok(number.as_f64().unwrap_or(0.0) as u64)
}

pub trait StarJsonExt {
    fn star_i64(&self) -> Result<i64>;
    fn star_u64(&self) -> Result<u64>;
    fn star_f64(&self) -> Result<f64>;

    fn star_i32(&self) -> Result<i32> {
        i32::try_from(self.star_i64()?)
            .map_err(|_| anyhow::anyhow!("numeric value is outside i32 range"))
    }

    fn star_u32(&self) -> Result<u32> {
        u32::try_from(self.star_u64()?)
            .map_err(|_| anyhow::anyhow!("numeric value is outside u32 range"))
    }

    fn star_f32(&self) -> Result<f32> {
        let value = self.star_f64()?;
        let converted = value as f32;
        if converted.is_finite() || value == 0.0 {
            Ok(converted)
        } else {
            bail!("numeric value is outside finite f32 range")
        }
    }
}

impl StarJsonExt for Value {
    fn star_i64(&self) -> Result<i64> {
        let number = self
            .as_number()
            .ok_or_else(|| anyhow::anyhow!("expected a numeric JSON value, got {}", type_name(self)))?;
        if let Some(value) = number.as_i64() {
            return Ok(value);
        }
        if let Some(value) = number.as_u64() {
            return i64::try_from(value)
                .map_err(|_| anyhow::anyhow!("unsigned numeric value is outside i64 range"));
        }
        let value = number
            .as_f64()
            .ok_or_else(|| anyhow::anyhow!("numeric JSON value cannot be represented as f64"))?;
        if !value.is_finite() {
            bail!("cannot convert non-finite floating value to integer");
        }
        let truncated = value.trunc();
        // Use explicit power-of-two bounds. `i64::MAX as f64` rounds up to
        // 2^63, which would otherwise admit one out-of-range value.
        if truncated < -9_223_372_036_854_775_808.0
            || truncated >= 9_223_372_036_854_775_808.0
        {
            bail!("floating value is outside i64 range");
        }
        Ok(truncated as i64)
    }

    fn star_u64(&self) -> Result<u64> {
        let number = self
            .as_number()
            .ok_or_else(|| anyhow::anyhow!("expected a numeric JSON value, got {}", type_name(self)))?;
        if let Some(value) = number.as_u64() {
            return Ok(value);
        }
        if let Some(value) = number.as_i64() {
            return u64::try_from(value)
                .map_err(|_| anyhow::anyhow!("negative numeric value cannot be converted to unsigned integer"));
        }
        let value = number
            .as_f64()
            .ok_or_else(|| anyhow::anyhow!("numeric JSON value cannot be represented as f64"))?;
        if !value.is_finite() {
            bail!("cannot convert non-finite floating value to unsigned integer");
        }
        let truncated = value.trunc();
        if truncated < 0.0 || truncated >= 18_446_744_073_709_551_616.0 {
            bail!("floating value is outside u64 range");
        }
        Ok(truncated as u64)
    }

    fn star_f64(&self) -> Result<f64> {
        let number = self
            .as_number()
            .ok_or_else(|| anyhow::anyhow!("expected a numeric JSON value, got {}", type_name(self)))?;
        let value = number
            .as_f64()
            .ok_or_else(|| anyhow::anyhow!("numeric JSON value cannot be represented as f64"))?;
        if !value.is_finite() {
            bail!("numeric value must be finite");
        }
        Ok(value)
    }
}

/// Equality matching Vanilla's `Star::Json::operator==` numeric behaviour.
/// Integer and floating representations compare equal only when both their
/// double values and their integer conversions agree.
pub fn star_json_eq(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left_number), Value::Number(right_number)) => {
            match (left_number.is_f64(), right_number.is_f64()) {
                (true, true) => left_number.as_f64() == right_number.as_f64(),
                (false, false) => left.star_i64().ok() == right.star_i64().ok(),
                _ => {
                    match (
                        left.star_f64(),
                        right.star_f64(),
                        left.star_i64(),
                        right.star_i64(),
                    ) {
                        (Ok(left_float), Ok(right_float), Ok(left_int), Ok(right_int)) => {
                            left_float == right_float && left_int == right_int
                        }
                        _ => false,
                    }
                }
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right.iter())
                    .all(|(left, right)| star_json_eq(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, left_value)| {
                    right
                        .get(key)
                        .is_some_and(|right_value| star_json_eq(left_value, right_value))
                })
        }
        _ => left == right,
    }
}

pub fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_i64() || number.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}


/// Resolve a Vanilla JavaScript-like JSON query path such as
/// `foo.bar[4].baz` (`JsonPath::pathGet`). Object keys are case-sensitive and
/// array indices are decimal non-negative integers.
pub fn query_star_json<'a>(root: &'a Value, path: &str) -> Result<&'a Value> {
    find_star_json(root, path)?.ok_or_else(|| anyhow!("no value at JSON query path '{path}'"))
}

/// `JsonPath::pathFind`: `None` when nothing is there; only a malformed path
/// is an error.
pub fn find_star_json<'a>(root: &'a Value, path: &str) -> Result<Option<&'a Value>> {
    let bytes = path.as_bytes();
    let mut cursor = 0usize;
    let mut value = root;
    while cursor < bytes.len() {
        let segment = match bytes[cursor] {
            b'.' => bail!("entry starts with '.' in JSON query path '{path}'"),
            b'[' => {
                let start = cursor + 1;
                cursor = start + bytes[start..].iter().take_while(|byte| byte.is_ascii_digit()).count();
                if bytes.get(cursor) != Some(&b']') {
                    bail!("array has no trailing ']' or contains an invalid character in JSON query path '{path}'");
                }
                cursor += 1;
                &path[start..cursor - 1]
            }
            _ => {
                let start = cursor;
                cursor += bytes[start..].iter().take_while(|byte| !matches!(byte, b'.' | b'[')).count();
                &path[start..cursor]
            }
        };
        if bytes.get(cursor) == Some(&b'.') { cursor += 1; }
        let next = match value {
            Value::Array(array) => segment.parse::<usize>().ok().and_then(|index| array.get(index)),
            Value::Object(object) => object.get(segment),
            _ => None,
        };
        let Some(next) = next else { return Ok(None) };
        value = next;
    }
    Ok(Some(value))
}

/// `Json::repr(pretty)`: the text of `sb.printJson`. Floats have six digits
/// and keys are written as they are, so this is for reading, not for storing.
pub fn star_json_text(value: &Value, pretty: usize) -> String {
    let mut out = String::new();
    write_star_json(value, pretty, 0, &mut out);
    out
}

/// `states`: the depth of the state stack of Vanilla's `JsonWriter`, half of
/// which is the indentation; lists count too, but break no lines.
fn write_star_json(value: &Value, pretty: usize, states: usize, out: &mut String) {
    let line = |out: &mut String, states: usize| {
        if pretty > 0 { out.push('\n'); }
        out.extend(std::iter::repeat_n(' ', states / 2 * pretty));
    };
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(_) => out.push_str(&crate::starbound_lua::convert::text(value).unwrap_or_default()),
        Value::String(text) => {
            out.push('"');
            for character in text.chars() {
                match character {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\u{8}' => out.push_str("\\b"),
                    '\u{c}' => out.push_str("\\f"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    control if control < ' ' => out.push_str(&format!("\\u{:04x}", control as u32)),
                    other => out.push(other),
                }
            }
            out.push('"');
        }
        Value::Array(list) => {
            out.push('[');
            for (index, entry) in list.iter().enumerate() {
                if index > 0 { out.push_str(if pretty > 0 { ", " } else { "," }); }
                write_star_json(entry, pretty, states + 2, out);
            }
            out.push(']');
        }
        Value::Object(object) => {
            out.push('{');
            for (index, (key, entry)) in object.iter().enumerate() {
                if index > 0 { out.push(','); }
                line(out, states + 2);
                out.push('"');
                out.push_str(key);
                out.push_str(if pretty > 0 { "\" : " } else { "\":" });
                write_star_json(entry, pretty, states + 2, out);
            }
            line(out, states);
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn integer_accessor_accepts_float_and_truncates_toward_zero() {
        assert_eq!(json!(4.9).star_i64().unwrap(), 4);
        assert_eq!(json!(-4.9).star_i64().unwrap(), -4);
        assert_eq!(json!(4).star_i64().unwrap(), 4);
    }

    #[test]
    fn unsigned_accessor_rejects_negative_values_safely() {
        assert!(json!(-1).star_u64().is_err());
        assert!(json!(-1.0).star_u64().is_err());
    }

    #[test]
    fn queries_vanilla_style_paths() {
        let value = json!({"foo": {"bar": [{"baz": 42}]}});
        assert_eq!(query_star_json(&value, "foo.bar[0].baz").unwrap(), &json!(42));
        assert!(query_star_json(&value, ".foo").is_err());
        assert!(query_star_json(&value, "foo.bar[2]").is_err());
    }

    #[test]
    fn numeric_equality_matches_vanilla_cross_type_rule() {
        assert!(star_json_eq(&json!(3), &json!(3.0)));
        assert!(!star_json_eq(&json!(3), &json!(3.5)));
        assert!(star_json_eq(&json!([1, {"x": 2.0}]), &json!([1.0, {"x": 2}])));
    }
}

#[cfg(test)]
mod wire_integer_tests {
    use super::*;

    #[test]
    fn unsigned_json_integer_preserves_native_int64_bits() {
        assert_eq!(starbound_wire_json_int(&Number::from(i64::MAX as u64)), Some(i64::MAX));
        assert_eq!(starbound_wire_json_int(&Number::from(i64::MAX as u64 + 1)), Some(i64::MIN));
        assert_eq!(starbound_wire_json_int(&Number::from(u64::MAX)), Some(-1));
    }

    #[test]
    fn floating_json_number_is_not_reclassified_as_integer() {
        let number = Number::from_f64(1.0).expect("finite JSON number");
        assert_eq!(starbound_wire_json_int(&number), None);
    }
}

/// Vanilla Json holds infinite doubles and NaN (Lua `math.huge`, e.g. a
/// persistent effect's duration; `0/0` from a weapon builder's division);
/// serde_json cannot. Infinity is stored as the largest finite double, NaN as
/// the smallest one above zero, and both turn back when they return to Lua.
pub fn non_finite_to_json(number: f64) -> f64 {
    if number.is_nan() { NAN_IN_JSON } else { number.clamp(f64::MIN, f64::MAX) }
}

pub fn non_finite_from_json(number: f64) -> f64 {
    if number == f64::MAX { f64::INFINITY }
    else if number == f64::MIN { f64::NEG_INFINITY }
    else if number == NAN_IN_JSON { f64::NAN }
    else { number }
}

const NAN_IN_JSON: f64 = f64::from_bits(1);
