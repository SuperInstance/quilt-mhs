//! The `<VALUE>` of `write` and `preflight`.
//!
//! Valid JSON first, a bare word second:
//!
//! | typed as | read as |
//! |---|---|
//! | `65`, `-1` | an integer |
//! | `65.5`, `6.5e1` | a float |
//! | `true`, `false` | a boolean |
//! | `null` | no value (the device refuses it per channel) |
//! | `"hot"` | the string `hot` |
//! | `hot`, `A1`, `open` | a string — but only because none of them is valid JSON |
//! | `[1]`, `{"a":1}` | not a value (`bad_value`): valid JSON, refused as a value |
//!
//! The precedence matters for exactly one case: a word that happens to
//! parse as JSON is JSON. `true` is a boolean and `null` is no value even
//! where a string was meant; write `"true"` for the string. Anything else
//! that is not JSON — a word, a number JSON cannot carry (`1e400`), a
//! number with a leading plus (`+5`) — is a string, and a channel of
//! another kind refuses it with `bad_value`, naming the value it got.

use quilt_mhs::mhs::types::{MhsResult, MhsValue};
use serde_json::Value;

/// Read a command-line value: JSON when it parses as JSON, the text
/// itself as a string when it does not.
pub fn parse(text: &str) -> MhsResult<MhsValue> {
    match serde_json::from_str::<Value>(text) {
        Ok(json) => MhsValue::from_json(json),
        Err(_) => Ok(MhsValue::Str(text.to_string())),
    }
}
