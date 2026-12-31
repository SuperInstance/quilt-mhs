//! How a result and an error cross MCP: as the text of a tool result.
//!
//! MCP hands a tool's result to the model as content — here one text block
//! — so a Rust result has to become a string. The text is the result's JSON,
//! compact, with one rule that differs from serde's derived form: an
//! [`MhsValue`] is a plain scalar (`65.0`, `"open"`, `true`, `null`), exactly
//! as it is on the wire ([`crate::mhs::wire`]), never the tagged
//! `{"Float": 65.0}`. [`SampleJson`] is a sample in that spelling; a result
//! of any other type has no value in it and is serialized as it is.
//!
//! A device error is not a JSON-RPC error: it is a tool result with
//! `isError: true` whose text is the JSON of a [`ToolError`] —
//! `{"kind": "...", "message": "..."}`. `kind` is the wire's
//! [`WireErrorKind`] spelling, so an agent
//! that learned the wire's vocabulary already knows this one, and `message`
//! is the error's `Display`. Where the wire carries a third member — the
//! error itself — an agent-facing surface does not: a model has no use for
//! `{"SafetyViolation": ["dev:channel", "why"]}`. [`ToolError::to_mhs_error`]
//! rebuilds the error from the two members instead, which is what lets a
//! Rust client over MCP see the error the device produced.

use crate::mhs::types::{MhsError, MhsValue, Sample};
use crate::mhs::wire::WireErrorKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Serde plumbing for the one member MCP encodes differently from the
/// derived form: an [`MhsValue`] as a plain JSON scalar.
mod natural {
    use super::{MhsValue, Value};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(value: &MhsValue, serializer: S) -> Result<S::Ok, S::Error> {
        value.to_json().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<MhsValue, D::Error> {
        let json = Value::deserialize(deserializer)?;
        MhsValue::from_json(json).map_err(serde::de::Error::custom)
    }
}

/// A [`Sample`] as MCP carries it: the same members, declared in the same
/// order, with `value` as a scalar instead of serde's tagged form. A mirror
/// rather than a wrapper for the same reason as on the wire — serde has no
/// way to encode one member of a type differently while keeping the rest
/// derived — and held to the type by `tests/mcp.rs`, which sends a sample
/// whose members all differ through the server and checks that every one
/// of them survives.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SampleJson {
    /// The device the sample came from.
    pub device: String,
    /// The channel that was read or written.
    pub channel: String,
    /// The channel's value, as a plain scalar.
    #[serde(with = "natural")]
    pub value: MhsValue,
    /// The device clock at the read or write, in seconds.
    pub t: f64,
}

impl From<&Sample> for SampleJson {
    fn from(sample: &Sample) -> Self {
        SampleJson {
            device: sample.device.clone(),
            channel: sample.channel.clone(),
            value: sample.value.clone(),
            t: sample.t,
        }
    }
}

impl From<SampleJson> for Sample {
    fn from(json: SampleJson) -> Self {
        Sample {
            device: json.device,
            channel: json.channel,
            value: json.value,
            t: json.t,
        }
    }
}

/// The error a tool result with `isError: true` carries, as JSON:
/// `{"kind": "<snake_case>", "message": "<Display>"}`.
///
/// `kind` is what code switches on — the same string the wire protocol
/// gives the same error ([`WireErrorKind`]) — and `message` is for the
/// model and the human reading over its shoulder. The three kinds an agent
/// must not retry are `safety_violation`, `grant_required` and `aborted`
/// ([`MhsError::is_safety`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolError {
    /// The class of the failure, in the wire's snake_case spelling.
    pub kind: String,
    /// The error's `Display`.
    pub message: String,
}

impl ToolError {
    /// The tool-result form of a device error.
    pub fn from_error(error: &MhsError) -> Self {
        ToolError {
            kind: WireErrorKind::of(error).as_str().to_string(),
            message: error.to_string(),
        }
    }

    /// The compact JSON text of this error, as a tool result carries it.
    pub fn text(&self) -> String {
        compact(self).unwrap_or_else(|_| {
            // Unreachable for this type (two strings), but an error is
            // always owed a spelling: this one is valid JSON by hand.
            r#"{"kind":"transport","message":"mcp: error could not be encoded"}"#.to_string()
        })
    }

    /// The device error this text carries, rebuilt from its `kind` and its
    /// `message`.
    ///
    /// Every [`MhsError`] variant is rebuilt with its payloads. The message
    /// is the error's `Display`, whose grammar is fixed — a prefix that
    /// names the kind, then the payload — so the payload is what is left
    /// once the prefix comes off. [`MhsError::SafetyViolation`] carries two
    /// payloads, `device:channel` and the limit that fired, and they are
    /// the text on either side of the first `": "` after the prefix. (A
    /// device id or channel name that itself contains `": "` splits at the
    /// wrong place; the rebuilt error still prints the server's message
    /// exactly, only its two payloads are divided differently.)
    ///
    /// A message that does not follow the grammar, or a `kind` this crate
    /// does not know, comes back as [`MhsError::Transport`] carrying the
    /// message unchanged: never a panic, and never a silently wrong variant.
    pub fn to_mhs_error(&self) -> MhsError {
        rebuild(&self.kind, &self.message)
    }
}

impl From<&MhsError> for ToolError {
    fn from(error: &MhsError) -> Self {
        ToolError::from_error(error)
    }
}

impl From<MhsError> for ToolError {
    fn from(error: MhsError) -> Self {
        ToolError::from_error(&error)
    }
}

/// The grammar of [`MhsError`]'s `Display`, member by member. Written out
/// here rather than derived because nothing can turn a `Display` back into
/// payloads on its own; `tests/mcp.rs` sends every kind of error through
/// the server and checks that the client gets the same variant with the
/// same payloads, so a wording change in `types.rs` fails there instead of
/// quietly turning every rebuilt error into a `Transport` error.
mod grammar {
    pub const UNKNOWN: &str = "unknown device or channel: ";
    pub const SAFETY_VIOLATION: &str = "safety violation on ";
    pub const SAFETY_SEPARATOR: &str = ": ";
    pub const GRANT_REQUIRED: &str = "interlock grant required: ";
    pub const ABORTED: &str = "device latched after abort: ";
    pub const BAD_VALUE: &str = "bad value: ";
    pub const TRANSPORT: &str = "transport failure: ";
}

fn rebuild(kind: &str, message: &str) -> MhsError {
    /// What follows `prefix`, when the message starts with it.
    fn payload(message: &str, prefix: &str) -> Option<String> {
        message.strip_prefix(prefix).map(|rest| rest.to_string())
    }

    let rebuilt = match kind {
        "unknown" => payload(message, grammar::UNKNOWN).map(MhsError::Unknown),
        "safety_violation" => message
            .strip_prefix(grammar::SAFETY_VIOLATION)
            .and_then(|rest| rest.split_once(grammar::SAFETY_SEPARATOR))
            .map(|(channel, why)| MhsError::SafetyViolation(channel.to_string(), why.to_string())),
        "grant_required" => payload(message, grammar::GRANT_REQUIRED).map(MhsError::GrantRequired),
        "aborted" => payload(message, grammar::ABORTED).map(MhsError::Aborted),
        "bad_value" => payload(message, grammar::BAD_VALUE).map(MhsError::BadValue),
        "not_monotonic" => Some(MhsError::NotMonotonic),
        "transport" => Some(MhsError::Transport(
            message
                .strip_prefix(grammar::TRANSPORT)
                .unwrap_or(message)
                .to_string(),
        )),
        _ => None,
    };
    rebuilt.unwrap_or_else(|| MhsError::Transport(message.to_string()))
}

/// The compact JSON of a result, as the text of a tool result.
///
/// A failure is reported rather than unwrapped, as a [`MhsError::Transport`]
/// that the caller turns into a JSON-RPC internal error — it cannot happen
/// for the types this module puts in a result, but a response is always
/// owed, so there is no `unwrap` on the encoding path. (A non-finite `t`
/// is written as `null`, the way serde_json writes every non-finite float;
/// the device never produces one, because a tick that is not finite is
/// refused before it reaches the clock.)
pub fn compact<T: Serialize>(value: &T) -> Result<String, MhsError> {
    serde_json::to_string(value)
        .map_err(|e| MhsError::Transport(format!("mcp: result could not be encoded: {e}")))
}
