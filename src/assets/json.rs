use crate::assets::{star_json::star_json_eq, vanilla_map::vanilla_string_map_indices};
use anyhow::{bail, Context, Result};
use serde::{
    de::{self, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::{Map, Number, Value};
use std::{error::Error, fmt};

/// Parses the JSON dialect used by Starbound assets. Vanilla extends JSON with
/// line/block comments, BOM whitespace, and raw control characters in strings,
/// but it does not accept trailing commas and requires an object or array at the
/// document root. Numeric token types are preserved by `serde_json`.
pub fn parse_starbound_json(bytes: &[u8]) -> Result<Value> {
    let source = std::str::from_utf8(bytes).context("asset JSON is not valid UTF-8")?;
    let without_comments = strip_comments(source)?;
    let normalized = escape_raw_string_controls(&without_comments)?;
    let mut deserializer = serde_json::Deserializer::from_str(&normalized);
    let value = StrictJsonValue::deserialize(&mut deserializer)
        .context("parse Starbound JSON")?
        .0;
    deserializer.end().context("parse Starbound JSON trailing data")?;
    if !matches!(value, Value::Object(_) | Value::Array(_)) {
        bail!("expected JSON object or array at top level");
    }
    Ok(value)
}

struct StrictJsonValue(Value);

impl<'de> Deserialize<'de> for StrictJsonValue {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictJsonVisitor)
    }
}

struct StrictJsonVisitor;

impl<'de> Visitor<'de> for StrictJsonVisitor {
    type Value = StrictJsonValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a Starbound JSON value")
    }

    fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
        Ok(StrictJsonValue(Value::Null))
    }

    fn visit_none<E>(self) -> std::result::Result<Self::Value, E> {
        Ok(StrictJsonValue(Value::Null))
    }

    fn visit_bool<E>(self, value: bool) -> std::result::Result<Self::Value, E> {
        Ok(StrictJsonValue(Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> std::result::Result<Self::Value, E> {
        Ok(StrictJsonValue(Value::Number(Number::from(value))))
    }

    fn visit_u64<E>(self, value: u64) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        let value = i64::try_from(value)
            .map_err(|_| E::custom("Starbound JSON integer exceeds signed 64-bit range"))?;
        self.visit_i64(value)
    }

    fn visit_i128<E>(self, value: i128) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        let value = i64::try_from(value)
            .map_err(|_| E::custom("Starbound JSON integer exceeds signed 64-bit range"))?;
        self.visit_i64(value)
    }

    fn visit_u128<E>(self, value: u128) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        let value = i64::try_from(value)
            .map_err(|_| E::custom("Starbound JSON integer exceeds signed 64-bit range"))?;
        self.visit_i64(value)
    }

    fn visit_f64<E>(self, value: f64) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        Number::from_f64(value)
            .map(Value::Number)
            .map(StrictJsonValue)
            .ok_or_else(|| E::custom("Starbound JSON floating-point value is not finite"))
    }

    fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E> {
        Ok(StrictJsonValue(Value::String(value.to_owned())))
    }

    fn visit_string<E>(self, value: String) -> std::result::Result<Self::Value, E> {
        Ok(StrictJsonValue(Value::String(value)))
    }

    fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element::<StrictJsonValue>()? {
            values.push(value.0);
        }
        Ok(StrictJsonValue(Value::Array(values)))
    }

    fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut entries = Vec::<(String, Value)>::new();
        let mut seen = std::collections::BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom(format!(
                    "Json object contains a duplicate entry for key '{key}'"
                )));
            }
            let value = map.next_value::<StrictJsonValue>()?;
            entries.push((key, value.0));
        }

        // JsonBuilderStream::endObject pops key/value pairs from its parser
        // stack, therefore native JsonObject insertion order is the reverse of
        // textual order. JsonObject is a StringMap, whose observable iteration
        // order is the resulting FlatHashMap bucket order.
        entries.reverse();
        let order = vanilla_string_map_indices(entries.iter().map(|(key, _)| key.as_str()));
        let mut entries = entries.into_iter().map(Some).collect::<Vec<_>>();
        let mut object = Map::new();
        for index in order {
            let (key, value) = entries[index]
                .take()
                .expect("Vanilla JSON map order index must be unique");
            object.insert(key, value);
        }
        Ok(StrictJsonValue(Value::Object(object)))
    }
}

fn strip_comments(source: &str) -> Result<String> {
    let bytes = source.as_bytes();
    let mut output = Vec::with_capacity(source.len());
    let mut index = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            output.push(byte);
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }

        if byte == b'"' {
            in_string = true;
            output.push(byte);
            index += 1;
            continue;
        }

        // Native JSON treats U+FEFF as whitespace. Preserve byte positions by
        // replacing the UTF-8 BOM sequence with ordinary spaces outside strings.
        if bytes[index..].starts_with(&[0xef, 0xbb, 0xbf]) {
            output.extend_from_slice(b"   ");
            index += 3;
            continue;
        }

        if byte == b'/' && index + 1 < bytes.len() {
            match bytes[index + 1] {
                b'/' => {
                    output.push(b' ');
                    index += 2;
                    while index < bytes.len() && !matches!(bytes[index], b'\n' | b'\r') {
                        index += 1;
                    }
                    if index < bytes.len() {
                        output.push(bytes[index]);
                        index += 1;
                    }
                    continue;
                }
                b'*' => {
                    output.push(b' ');
                    index += 2;
                    let mut closed = false;
                    while index + 1 < bytes.len() {
                        if bytes[index] == b'*' && bytes[index + 1] == b'/' {
                            index += 2;
                            closed = true;
                            break;
                        }
                        if matches!(bytes[index], b'\n' | b'\r') {
                            output.push(bytes[index]);
                        }
                        index += 1;
                    }
                    if !closed {
                        bail!("unterminated block comment in asset JSON");
                    }
                    continue;
                }
                _ => {}
            }
        }

        output.push(byte);
        index += 1;

        // JsonParser::number needs no digit after the dot (`0.`, `0.e4`);
        // serde_json does. Outside strings a dot only occurs in numbers.
        if byte == b'.'
            && output.iter().rev().nth(1).is_some_and(u8::is_ascii_digit)
            && !bytes.get(index).is_some_and(u8::is_ascii_digit)
        {
            output.push(b'0');
        }
    }

    if in_string {
        bail!("unterminated string in asset JSON");
    }
    String::from_utf8(output).context("comment-normalized asset JSON is not UTF-8")
}

/// Vanilla's JSON parser accepts raw ASCII control characters inside quoted
/// strings (except NUL). Strict RFC JSON parsers reject them, so normalize the
/// raw bytes into equivalent escapes before handing the document to serde_json.
/// This is especially important for older mods whose metadata contains literal
/// newlines or tabs in description fields.
fn escape_raw_string_controls(source: &str) -> Result<String> {
    let bytes = source.as_bytes();
    let mut output = Vec::with_capacity(source.len());
    let mut index = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    while index < bytes.len() {
        let byte = bytes[index];
        if !in_string {
            output.push(byte);
            if byte == b'"' {
                in_string = true;
            }
            index += 1;
            continue;
        }

        if escaped {
            // Keep normal JSON escapes intact. Vanilla rejects a backslash
            // followed by a raw control character, so retain that behaviour.
            if byte < 0x20 {
                bail!("bad string escape character in asset JSON");
            }
            output.push(byte);
            escaped = false;
            index += 1;
            continue;
        }

        match byte {
            b'\\' => {
                output.push(byte);
                escaped = true;
            }
            b'"' => {
                output.push(byte);
                in_string = false;
            }
            0 => bail!("unexpected NUL while reading string in asset JSON"),
            b'\n' => output.extend_from_slice(br"\n"),
            b'\r' => output.extend_from_slice(br"\r"),
            b'\t' => output.extend_from_slice(br"\t"),
            0x08 => output.extend_from_slice(br"\b"),
            0x0c => output.extend_from_slice(br"\f"),
            control if control < 0x20 => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                output.extend_from_slice(br"\u00");
                output.push(HEX[(control >> 4) as usize]);
                output.push(HEX[(control & 0x0f) as usize]);
            }
            _ => output.push(byte),
        }
        index += 1;
    }

    if in_string {
        bail!("unterminated string in asset JSON");
    }
    String::from_utf8(output).context("control-normalized asset JSON is not UTF-8")
}

#[derive(Debug, Clone)]
pub struct PatchTestFailure {
    pub path: String,
    pub detail: String,
}

impl fmt::Display for PatchTestFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "patch test failed at '{}': {}", self.path, self.detail)
    }
}

impl Error for PatchTestFailure {}

pub fn apply_patch(mut base: Value, operations: &[Value]) -> Result<Value> {
    for operation in operations {
        base = apply_operation(base, operation)?;
    }
    Ok(base)
}

fn apply_operation(base: Value, operation: &Value) -> Result<Value> {
    let object = operation
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("patch operation must be an object"))?;
    let op = object
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("patch operation is missing string field 'op'"))?;
    let path = object
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("patch operation '{op}' is missing string field 'path'"))?;

    match op {
        "test" => {
            let inverse = object.get("inverse").and_then(Value::as_bool).unwrap_or(false);
            let actual = pointer_get(&base, path);
            let expected = object.get("value");
            let matched = match expected {
                Some(expected) => actual.as_ref().is_ok_and(|actual| star_json_eq(actual, expected)),
                None => actual.is_ok(),
            };
            if matched ^ inverse {
                Ok(base)
            } else {
                Err(PatchTestFailure {
                    path: path.to_owned(),
                    detail: format!("expected {:?}, found {:?}", expected, actual.ok()),
                }
                .into())
            }
        }
        "remove" => pointer_remove(base, path),
        "add" => pointer_add(
            base,
            path,
            object.get("value").cloned().ok_or_else(|| anyhow::anyhow!("add operation is missing value"))?,
        ),
        "replace" => {
            let value = object.get("value").cloned().ok_or_else(|| anyhow::anyhow!("replace operation is missing value"))?;
            pointer_add(pointer_remove(base, path)?, path, value)
        }
        "move" => {
            let from = object.get("from").and_then(Value::as_str).ok_or_else(|| anyhow::anyhow!("move operation is missing from"))?;
            let value = pointer_get(&base, from)?.clone();
            pointer_add(pointer_remove(base, from)?, path, value)
        }
        "copy" => {
            let from = object.get("from").and_then(Value::as_str).ok_or_else(|| anyhow::anyhow!("copy operation is missing from"))?;
            let value = pointer_get(&base, from)?.clone();
            pointer_add(base, path, value)
        }
        _ => bail!("invalid patch operation '{op}'"),
    }
}

fn pointer_tokens(pointer: &str) -> Result<Vec<String>> {
    if pointer.is_empty() {
        return Ok(Vec::new());
    }
    if !pointer.starts_with('/') {
        bail!("JSON pointer '{pointer}' must be empty or begin with '/'");
    }
    pointer[1..]
        .split('/')
        .map(|token| unescape_pointer_token(token))
        .collect()
}

fn unescape_pointer_token(token: &str) -> Result<String> {
    let mut result = String::with_capacity(token.len());
    let mut chars = token.chars();
    while let Some(character) = chars.next() {
        if character != '~' {
            result.push(character);
            continue;
        }
        match chars.next() {
            Some('0') => result.push('~'),
            Some('1') => result.push('/'),
            Some(other) => bail!("invalid JSON pointer escape '~{other}'"),
            None => bail!("incomplete JSON pointer escape"),
        }
    }
    Ok(result)
}

fn pointer_get<'a>(value: &'a Value, pointer: &str) -> Result<&'a Value> {
    let mut current = value;
    for token in pointer_tokens(pointer)? {
        current = match current {
            Value::Object(object) => object.get(&token).ok_or_else(|| anyhow::anyhow!("object key '{token}' does not exist"))?,
            Value::Array(array) => {
                let index = token.parse::<usize>().with_context(|| format!("array index '{token}' is invalid"))?;
                array.get(index).ok_or_else(|| anyhow::anyhow!("array index {index} is out of range"))?
            }
            _ => bail!("cannot traverse through non-container JSON value"),
        };
    }
    Ok(current)
}

fn pointer_add(mut base: Value, pointer: &str, value: Value) -> Result<Value> {
    let tokens = pointer_tokens(pointer)?;
    if tokens.is_empty() {
        return Ok(value);
    }
    let (parents, final_token) = tokens.split_at(tokens.len() - 1);
    let parent = pointer_get_mut(&mut base, parents)?;
    let token = &final_token[0];
    match parent {
        Value::Object(object) => {
            object.insert(token.clone(), value);
        }
        Value::Array(array) => {
            if token == "-" {
                array.push(value);
            } else {
                let index = token.parse::<usize>().with_context(|| format!("array index '{token}' is invalid"))?;
                if index > array.len() {
                    bail!("array insertion index {index} is out of range");
                }
                array.insert(index, value);
            }
        }
        _ => bail!("cannot add a child to a non-container JSON value"),
    }
    Ok(base)
}

fn pointer_remove(mut base: Value, pointer: &str) -> Result<Value> {
    let tokens = pointer_tokens(pointer)?;
    if tokens.is_empty() {
        return Ok(Value::Null);
    }
    let (parents, final_token) = tokens.split_at(tokens.len() - 1);
    let parent = pointer_get_mut(&mut base, parents)?;
    let token = &final_token[0];
    match parent {
        Value::Object(object) => {
            object.remove(token).ok_or_else(|| anyhow::anyhow!("object key '{token}' does not exist"))?;
        }
        Value::Array(array) => {
            let index = token.parse::<usize>().with_context(|| format!("array index '{token}' is invalid"))?;
            if index >= array.len() {
                bail!("array removal index {index} is out of range");
            }
            array.remove(index);
        }
        _ => bail!("cannot remove a child from a non-container JSON value"),
    }
    Ok(base)
}

fn pointer_get_mut<'a>(value: &'a mut Value, tokens: &[String]) -> Result<&'a mut Value> {
    let mut current = value;
    for token in tokens {
        current = match current {
            Value::Object(object) => object.get_mut(token).ok_or_else(|| anyhow::anyhow!("object key '{token}' does not exist"))?,
            Value::Array(array) => {
                let index = token.parse::<usize>().with_context(|| format!("array index '{token}' is invalid"))?;
                array.get_mut(index).ok_or_else(|| anyhow::anyhow!("array index {index} is out of range"))?
            }
            _ => bail!("cannot traverse through non-container JSON value"),
        };
    }
    Ok(current)
}

pub fn object_or_empty(value: Value) -> Result<Map<String, Value>> {
    match value {
        Value::Object(object) => Ok(object),
        _ => bail!("asset metadata must be a JSON object"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_comments_and_bom() {
        let parsed = parse_starbound_json(br#"{
            // line
            "value": 4,
            "array": [1, 2]
            /* block */
        }"#).unwrap();
        assert_eq!(parsed, json!({"value": 4, "array": [1, 2]}));
        assert_eq!(parse_starbound_json("\u{feff}{\"value\":1}".as_bytes()).unwrap(), json!({"value": 1}));
    }

    #[test]
    fn object_iteration_matches_vanilla_reverse_inserted_string_map_order() {
        let parsed = parse_starbound_json(br#"{"a":1,"i":2}"#).unwrap();
        let keys = parsed
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        assert_eq!(keys, vec!["i", "a"]);
    }

    #[test]
    fn rejects_duplicate_object_keys_like_vanilla() {
        let error = parse_starbound_json(br#"{"name":"first","name":"second"}"#)
            .unwrap_err();
        assert!(format!("{error:#}").contains("duplicate entry"));
    }

    #[test]
    fn rejects_integer_outside_vanilla_signed_range() {
        let error = parse_starbound_json(br#"{"value":18446744073709551615}"#)
            .unwrap_err();
        assert!(format!("{error:#}").contains("signed 64-bit"));
    }

    #[test]
    fn accepts_numbers_without_fraction_digits_like_vanilla() {
        let parsed = parse_starbound_json(br#"{"a": 0., "b": [-2.,0.e4], "c": "0. x", "d": 1.5e2}"#).unwrap();
        assert_eq!(parsed, json!({"a": 0.0, "b": [-2.0, 0.0], "c": "0. x", "d": 150.0}));
        assert!(parse_starbound_json(br#"{"a": .5}"#).is_err());
        assert!(parse_starbound_json(br#"{"a": 1..2}"#).is_err());
    }

    #[test]
    fn rejects_trailing_commas_like_vanilla() {
        assert!(parse_starbound_json(br#"{"value": 1,}"#).is_err());
        assert!(parse_starbound_json(br#"[1, 2,]"#).is_err());
    }

    #[test]
    fn requires_container_at_document_root_like_vanilla() {
        assert!(parse_starbound_json(b"42").is_err());
        assert!(parse_starbound_json(br#""fragment""#).is_err());
    }

    #[test]
    fn accepts_raw_controls_inside_strings_like_vanilla() {
        let parsed = parse_starbound_json(
            b"{\"description\":\"line one\nline two\tindented\x0bvertical\"}",
        )
        .unwrap();
        assert_eq!(
            parsed,
            json!({"description": "line one\nline two\tindented\u{000b}vertical"})
        );
    }

    #[test]
    fn rejects_nul_inside_strings_like_vanilla() {
        let error = parse_starbound_json(b"{\"value\":\"a\0b\"}").unwrap_err();
        assert!(error.to_string().contains("NUL"));
    }

    #[test]
    fn applies_starbound_patch_operations() {
        let base = json!({"name": "before", "array": [1, 3]});
        let patched = apply_patch(base, &[
            json!({"op": "replace", "path": "/name", "value": "after"}),
            json!({"op": "add", "path": "/array/1", "value": 2}),
        ]).unwrap();
        assert_eq!(patched, json!({"name": "after", "array": [1, 2, 3]}));
    }

    #[test]
    fn patch_test_uses_vanilla_numeric_equality() {
        let base = json!({"threshold": 3.0});
        let patched = apply_patch(
            base,
            &[json!({"op": "test", "path": "/threshold", "value": 3})],
        )
        .unwrap();
        assert_eq!(patched, json!({"threshold": 3.0}));
    }
}
