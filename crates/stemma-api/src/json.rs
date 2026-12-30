//! The pieces of the JSON that the layer writes by hand (ADR-018).

use std::fmt::{Display, Write};

/// The `schema` of every JSON object the program writes (ADR-018). One number covers all of them:
/// removing, renaming, or retyping a field of any object raises it.
pub const JSON_SCHEMA: u32 = 1;

/// A string as a JSON string literal.
#[must_use]
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A text as a JSON string, or `null` without one.
#[must_use]
pub fn json_or_null(value: Option<String>) -> String {
    value.map_or_else(|| "null".to_owned(), |text| quote(&text))
}

/// A value for JSON: its text as a string, or `null` if the pointer does not exist.
#[must_use]
pub fn json_value<T: Display>(value: Option<&T>) -> String {
    value.map_or_else(|| "null".to_owned(), |v| quote(&v.to_string()))
}

/// A number for JSON, or `null` without one.
#[must_use]
pub fn json_number<T: Display>(value: Option<T>) -> String {
    value.map_or_else(|| "null".to_owned(), |n| n.to_string())
}
