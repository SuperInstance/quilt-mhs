//! Failures as the CLI reports them: one JSON object on stderr.
//!
//! ```text
//! {"error":{"kind":"safety_violation","message":"safety violation on mock-thermal-01:bath.setpoint: value Int(150) outside declared range (0.0, 100.0)"}}
//! ```
//!
//! `kind` is for a script: one stable snake_case string per `MhsError`
//! variant, the same string the wire protocol sends (`unknown`,
//! `safety_violation`, `grant_required`, `aborted`, `bad_value`,
//! `not_monotonic`, `transport`). `message` is for a person: the error's
//! own `Display`.

use quilt_mhs::mhs::types::MhsError;
use std::borrow::Cow;

/// The snake_case name of an `MhsError` variant — `"safety_violation"`,
/// `"bad_value"`, ... — the value of `kind` in the error object.
///
/// The seven variants the crate has today are named here explicitly, so
/// the spelling is pinned by a test and cannot drift from the wire's.
/// `MhsError` is `#[non_exhaustive]` — the real MHS specification will
/// add kinds — so a wildcard arm is forced on this match. It names a new
/// variant from the name serde writes for it (its Rust name, snake_cased)
/// rather than calling it `transport`: a kind an agent retries when the
/// device refused is the one mistake that must not happen here.
pub fn kind(error: &MhsError) -> Cow<'static, str> {
    match error {
        MhsError::Unknown(_) => "unknown".into(),
        MhsError::SafetyViolation(..) => "safety_violation".into(),
        MhsError::GrantRequired(_) => "grant_required".into(),
        MhsError::Aborted(_) => "aborted".into(),
        MhsError::BadValue(_) => "bad_value".into(),
        MhsError::NotMonotonic => "not_monotonic".into(),
        MhsError::Transport(_) => "transport".into(),
        other => declared_name(other),
    }
}

/// The snake_case name of a variant this crate does not know, taken from
/// serde's externally tagged form (`{"Timeout": "..."}` names `Timeout`;
/// a variant with no payload is written as the bare name). `unknown` if
/// even that cannot be read.
fn declared_name(error: &MhsError) -> Cow<'static, str> {
    let name = match serde_json::to_value(error) {
        Ok(serde_json::Value::String(name)) => Some(name),
        Ok(serde_json::Value::Object(fields)) if fields.len() == 1 => {
            fields.into_iter().next().map(|(name, _)| name)
        }
        _ => None,
    };
    match name {
        Some(name) => snake_case(&name).into(),
        None => "unknown".into(),
    }
}

/// `SafetyViolation` to `safety_violation`: an underscore before every
/// capital that does not start the word, everything lowercased.
fn snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (index, ch) in name.chars().enumerate() {
        if index > 0 && ch.is_uppercase() {
            out.push('_');
        }
        out.extend(ch.to_lowercase());
    }
    out
}

/// The one-line JSON object the CLI prints on stderr for `error`.
pub fn report(error: &MhsError) -> String {
    serde_json::json!({
        "error": {
            "kind": kind(error),
            "message": error.to_string(),
        }
    })
    .to_string()
}
