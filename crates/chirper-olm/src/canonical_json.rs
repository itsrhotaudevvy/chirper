//! Matrix canonical JSON (Appendix 3 of the Matrix specification): no insignificant whitespace,
//! object keys sorted by code point, integers only, and the minimal string escapes.
//!
//! Escapes follow mautrix-go's canonical JSON and its tests: `"`, `\` and the control characters
//! are escaped, the five short forms are used where they exist, and the rest use `\uXXXX` with
//! uppercase hex. Every other character is written as raw UTF-8.

use std::fmt::Write;

use serde_json::Value;

use crate::error::{Error, Result};

/// Largest integer magnitude canonical JSON allows: 2^53 - 1.
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// Serializes `value` in canonical form.
pub fn canonical_json(value: &Value) -> Result<String> {
    let mut out = String::new();
    write_value(&mut out, value)?;
    Ok(out)
}

fn write_value(out: &mut String, value: &Value) -> Result<()> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => write_number(out, number)?,
        Value::String(text) => write_string(out, text),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(out, item)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(out, key);
                out.push(':');
                write_value(out, &map[key.as_str()])?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn write_number(out: &mut String, number: &serde_json::Number) -> Result<()> {
    let integer = number
        .as_i64()
        .ok_or(Error::InvalidInput("canonical json allows integers only"))?;
    if !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&integer) {
        return Err(Error::InvalidInput("canonical json integer out of range"));
    }
    write!(out, "{integer}").map_err(|_| Error::InvalidInput("canonical json write"))
}

fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{0c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn sorts_keys_and_removes_whitespace() {
        let value = json!({"b": "two", "a": 1, "c": [true, false, null]});
        assert_eq!(
            canonical_json(&value).unwrap(),
            r#"{"a":1,"b":"two","c":[true,false,null]}"#
        );
    }

    #[test]
    fn sorts_nested_objects_and_empty_containers() {
        let value = json!({"B": {"4": 4, "3": 3}, "A": {"1": 1, "2": 2}, "e": {}, "f": []});
        assert_eq!(
            canonical_json(&value).unwrap(),
            r#"{"A":{"1":1,"2":2},"B":{"3":3,"4":4},"e":{},"f":[]}"#
        );
    }

    #[test]
    fn keys_sort_by_code_point_not_locale() {
        let value = json!({"é": 1, "z": 2, "A": 3});
        assert_eq!(canonical_json(&value).unwrap(), r#"{"A":3,"z":2,"é":1}"#);
    }

    #[test]
    fn integers_at_the_safe_bounds() {
        assert_eq!(
            canonical_json(&json!(9007199254740991i64)).unwrap(),
            "9007199254740991"
        );
        assert_eq!(
            canonical_json(&json!(-9007199254740991i64)).unwrap(),
            "-9007199254740991"
        );
        assert!(canonical_json(&json!(9007199254740992i64)).is_err());
        assert!(canonical_json(&json!(u64::MAX)).is_err());
    }

    #[test]
    fn floats_are_rejected() {
        assert!(canonical_json(&json!(1.5)).is_err());
        assert!(canonical_json(&json!({"x": 0.1})).is_err());
    }

    /// The escape table from mautrix-go's canonical JSON tests.
    #[test]
    fn escapes_match_mautrix_vectors() {
        let control: String = (0u8..0x20).map(char::from).collect();
        assert_eq!(
            canonical_json(&Value::String(control)).unwrap(),
            "\"\\u0000\\u0001\\u0002\\u0003\\u0004\\u0005\\u0006\\u0007\\b\\t\\n\\u000B\\f\\r\\u000E\\u000F\\u0010\\u0011\\u0012\\u0013\\u0014\\u0015\\u0016\\u0017\\u0018\\u0019\\u001A\\u001B\\u001C\\u001D\\u001E\\u001F\""
        );
        assert_eq!(canonical_json(&json!("a\\B\"/")).unwrap(), r#""a\\B\"/""#);
        assert_eq!(
            canonical_json(&json!("\u{1F600}\u{2028}")).unwrap(),
            "\"\u{1F600}\u{2028}\""
        );
    }
}
