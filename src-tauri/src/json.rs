//! Small helpers for working with loosely typed JSON values.
//!
//! The interface sends settings, accounts and messages as plain JSON objects
//! and expects the same shape back. Instead of mirroring every field in a
//! Rust struct (which would silently drop fields the interface adds later),
//! the core keeps such records as `serde_json::Value` and *cleans* them with
//! the helpers below: wrong types become safe defaults, strings are cut to a
//! maximum length and identifiers are checked against a strict pattern.

use serde_json::{Map, Value};

/// A string value cut to at most `max` characters, or "" for other types.
pub fn s(v: &Value, max: usize) -> String {
    match v.as_str() {
        Some(t) => truncate(t, max),
        None => String::new(),
    }
}

/// `text` cut to at most `max` characters (never inside a character).
pub fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((i, _)) => text[..i].to_string(),
        None => text.to_string(),
    }
}

/// Identifier pattern used for accounts, rules, tags, templates ...:
/// `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`. It keeps ids safe to use in file
/// names, keys of JSON objects and HTML attributes.
pub fn valid_id(v: &Value) -> bool {
    v.as_str().is_some_and(valid_id_str)
}

/// See [`valid_id`].
pub fn valid_id_str(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
}

/// A fresh random identifier (UUID v4), valid for [`valid_id`].
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// The id of `v` when it is valid, otherwise a fresh one.
pub fn id_or_new(v: &Value) -> String {
    if valid_id(v) { v.as_str().unwrap_or_default().to_string() } else { new_id() }
}

/// JavaScript-like truthiness for "x !== false" style options.
pub fn not_false(v: &Value) -> bool {
    !matches!(v, Value::Bool(false))
}

/// JavaScript truthiness (`!!x`).
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(t) => !t.is_empty(),
        _ => true,
    }
}

/// JavaScript-like "x === true".
pub fn is_true(v: &Value) -> bool {
    matches!(v, Value::Bool(true))
}

/// A number like JavaScript's `Number(v)`: numbers, numeric strings and
/// booleans; everything else is NaN (returned as None).
pub fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(t) => {
            let t = t.trim();
            if t.is_empty() { Some(0.0) } else { t.parse::<f64>().ok() }
        }
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Null => Some(0.0),
        _ => None,
    }
}

/// `v` as an object, or an empty one.
pub fn obj(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

/// `v` as an array, or an empty one.
pub fn arr(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

/// Is `v` a plain object (not an array, not null)?
pub fn is_obj(v: &Value) -> bool {
    v.is_object()
}

/// Read a nested value by keys ("a", "b" → v.a.b); Null when missing.
pub fn at<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
    let mut cur = v;
    for k in path {
        match cur.get(*k) {
            Some(x) => cur = x,
            None => return &Value::Null,
        }
    }
    cur
}

/// Is `color` a "#rrggbb" colour?
pub fn is_hex_color(color: &str) -> bool {
    color.len() == 7 && color.starts_with('#') && color[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// Shallow merge of objects: later keys win (like `{...a, ...b}`).
pub fn merge(base: &Value, over: &Value) -> Value {
    let mut out = obj(base);
    if let Some(o) = over.as_object() {
        for (k, v) in o {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// Current time in milliseconds since 1970 (like `Date.now()`).
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids() {
        assert!(valid_id(&json!("abc-1_2")));
        assert!(!valid_id(&json!("-abc")));
        assert!(!valid_id(&json!("a b")));
        assert!(!valid_id(&json!(5)));
        assert!(valid_id(&json!(new_id())));
        assert!(!valid_id_str(&"a".repeat(65)));
    }

    #[test]
    fn strings() {
        assert_eq!(s(&json!("äöü"), 2), "äö");
        assert_eq!(s(&json!(3), 2), "");
        assert_eq!(num(&json!("12")), Some(12.0));
        assert_eq!(num(&json!("x")), None);
        assert!(is_hex_color("#a0B0c0"));
        assert!(!is_hex_color("#a0B0c"));
    }
}
