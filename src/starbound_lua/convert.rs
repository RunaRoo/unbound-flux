//! What Vanilla's `LuaConverter`s accept for a callback argument, applied to
//! the JSON form of the argument.
//! Every callback goes through these, so a script gets the same leniency
//! everywhere: `"5"` and `5.7` are the integer 5, `5` is the string "5".

use serde_json::Value as JsonValue;
use std::borrow::Cow;

/// `toString(double)`: `%g` with six digits.
pub fn float_text(number: f64) -> String {
    if number.is_nan() { return if number.is_sign_negative() { "-nan(ind)" } else { "nan" }.to_owned(); }
    if number.is_infinite() { return if number > 0.0 { "inf" } else { "-inf" }.to_owned(); }
    if number == 0.0 { return if number.is_sign_negative() { "-0" } else { "0" }.to_owned(); }
    let trim = |text: &str| -> String {
        if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_owned() } else { text.to_owned() }
    };
    let scientific = format!("{number:.5e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-4..6).contains(&exponent) {
        let places = (5 - exponent).max(0) as usize;
        trim(&format!("{number:.places$}"))
    } else {
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", trim(mantissa), exponent.abs())
    }
}

/// The double a JSON number stands for, infinity and NaN included.
pub fn as_float(value: &JsonValue) -> Option<f64> {
    value.as_f64().map(crate::assets::star_json::non_finite_from_json)
}

/// `LuaConverter<String>`: numbers are strings too.
pub fn text(value: &JsonValue) -> Option<Cow<'_, str>> {
    match value {
        JsonValue::String(text) => Some(Cow::Borrowed(text)),
        JsonValue::Number(number) => Some(Cow::Owned(match number.as_i64() {
            Some(integer) => integer.to_string(),
            None => float_text(as_float(value)?),
        })),
        _ => None,
    }
}

/// `maybeLexicalCast` reads the whole text as one number.
fn lexical_float(text: &str) -> Option<f64> {
    let plain = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'));
    if plain { text.parse().ok() } else { None }
}

/// `LuaIntConverter`: floats and numeric strings are cut to an integer. NaN
/// and out-of-range floats give the x86 "indefinite" integer.
pub fn integer(value: &JsonValue) -> Option<i64> {
    let cut = |number: f64| if number.is_finite() && number.abs() < 9.3e18 { number as i64 } else { i64::MIN };
    match value {
        JsonValue::Number(number) => number.as_i64()
            .or_else(|| number.as_u64().map(|unsigned| unsigned as i64))
            .or_else(|| as_float(value).map(cut)),
        JsonValue::String(text) => text.parse::<i64>().ok().or_else(|| lexical_float(text).map(cut)),
        _ => None,
    }
}

/// `LuaFloatConverter`.
pub fn float(value: &JsonValue) -> Option<f64> {
    match value {
        JsonValue::Number(_) => as_float(value),
        JsonValue::String(text) => lexical_float(text),
        _ => None,
    }
}

/// `LuaConverter<bool>`: nil is false, a boolean itself, anything else true.
pub fn boolean(value: Option<&JsonValue>) -> bool {
    match value {
        None | Some(JsonValue::Null) => false,
        Some(JsonValue::Bool(value)) => *value,
        Some(_) => true,
    }
}

/// Entry `index` (from 0) of a Lua table: a list, or a table with holes or
/// names besides, whose integer keys became text.
pub fn entry(value: &JsonValue, index: usize) -> Option<&JsonValue> {
    match value {
        JsonValue::Array(list) => list.get(index),
        JsonValue::Object(object) => object.get(&(index + 1).to_string()),
        _ => None,
    }
}

/// `LuaConverter<Vec2F>`: the first two entries; more are ignored.
pub fn vec2(value: &JsonValue) -> Option<[f32; 2]> {
    Some([float(entry(value, 0)?)? as f32, float(entry(value, 1)?)? as f32])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_and_strings_convert_as_in_vanilla() {
        assert_eq!(integer(&json!(1.9)), Some(1));
        assert_eq!(integer(&json!(-1.9)), Some(-1));
        assert_eq!(integer(&json!("12")), Some(12));
        assert_eq!(integer(&json!("3.7")), Some(3));
        assert_eq!(integer(&json!("x")), None);
        assert_eq!(integer(&json!(true)), None);
        assert_eq!(float(&json!("2.5")), Some(2.5));
        assert_eq!(float(&json!("inf")), None);
        assert_eq!(text(&json!(5)).unwrap(), "5");
        assert_eq!(text(&json!(1.0)).unwrap(), "1");
        assert_eq!(text(&json!(1.0 / 3.0)).unwrap(), "0.333333");
        assert_eq!(text(&json!(1234567.0)).unwrap(), "1.23457e+06");
        assert_eq!(text(&json!({})), None);
        assert_eq!(vec2(&json!([1, "2", 3])), Some([1.0, 2.0]));
        assert_eq!(vec2(&json!({"1": 1, "2": 2, "x": 3})), Some([1.0, 2.0]));
        assert_eq!(vec2(&json!([1])), None);
    }
}
