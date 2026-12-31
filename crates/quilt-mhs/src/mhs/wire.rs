//! The wire protocol: newline-delimited JSON request/response over any
//! `Read`/`Write`, so any language can be a transport (assumption **A-16**
//! in `MHS-SPEC-WATCH.md`). A Python instrument driver reads a line, calls
//! its SDK, writes a line; on the Rust side [`WireClient`] implements
//! [`MhsClient`] on one end of the pipe and [`serve`] (or [`WireServer`])
//! drives any `MhsClient` on the other. The protocol adds no behaviour of
//! its own: a call through the wire returns exactly what the same call on
//! the wrapped client returns, error variant and payload included, which
//! is what `tests/wire.rs` proves by running the conformance suite both
//! ways and comparing the reports character for character.
//!
//! # Framing
//!
//! UTF-8, one JSON object per line, lines end with `\n` (a trailing `\r`
//! is tolerated). Two kinds of line:
//!
//! - **Request** — `{"id": <u64 or null>, "method": "<name>", "params":
//!   {...}}`. `id` and `params` may be omitted (`params` then means `{}`).
//!   No other member is allowed: this is not JSON-RPC, and a request that
//!   carries `"jsonrpc"` is told so rather than silently accepted. The
//!   order of members in a request carries no meaning; the server reads
//!   them by name.
//! - **Response** — `{"id": <the request's id>, "ok": true, "result":
//!   <json>}` or `{"id": <the request's id>, "ok": false, "error":
//!   <WireError>}`. A response is exactly one line and answers exactly one
//!   request. The members of a result appear in the order the Rust type
//!   declares them, so a result is byte-for-byte the crate's own JSON for
//!   that type except where "Values" below says otherwise. A sample is
//!   the one result with a type of its own, [`SampleJson`], because its
//!   `value` is a plain scalar.
//!
//! A request whose `id` is `null` or absent is a **notification**: the
//! server acts on it (the device state changes exactly as for a request)
//! and never answers it — not even with an error. If you need to know what
//! happened, send a request. A line that is blank or whitespace only
//! produces nothing.
//!
//! # Methods
//!
//! Parameter names are snake_case. A request must carry exactly the
//! parameters its method takes: a missing, extra or wrongly typed
//! parameter is a `bad_request` that names the offender, checked before
//! the device is called, so a malformed request never reaches a device.
//!
//! | Method | Parameters | Result | Notes |
//! |---|---|---|---|
//! | `discover` | `{}` | array of device ids | |
//! | `manifest` | `{device}` | the device's manifest | exactly as the device declares it; run `validate()` before trusting it |
//! | `read` | `{device, channel}` | a sample | reads are pure |
//! | `write` | `{device, channel, value}` | a sample | the device enforces its envelope |
//! | `run_program` | `{steps: [command...]}` | a program receipt | a command is `{device, channel, value}` |
//! | `abort` | `{device, reason}` | an abort receipt | a blank `reason` is the device's to refuse (`BadValue` on the mock) |
//! | `hold_grant` | `{device, channel}` | `null` | interlock for a destructive channel |
//! | `release_grant` | `{device, channel}` | `null` | idempotent |
//! | `poll` | `{dt}` | the device clock | `dt` is a number, or a non-finite spelling (below) |
//! | `disturb` | `{device, channel, value}` | a sample | operator-side fault injection; `forbidden` unless the server allows faults |
//! | `preflight` | `{device, channel, value}` | `{accepted, violations, requires_grant}` | dry-run; the server's transport answers with its own check (the real envelope on a simulator, the manifest elsewhere) |
//!
//! # Values
//!
//! A `value` is always a JSON scalar — a number, a string, a boolean or
//! `null` — never a tagged object such as `{"Float": 65.0}`. The wire uses
//! [`MhsValue::from_json`] and [`MhsValue::to_json`] in both directions,
//! so the spelling is preserved: `65` is an `Int` and `65.0` is a `Float`,
//! and they stay that way across a round trip. A double crosses the wire
//! exactly — the same bits come out as went in, with all 17 significant
//! digits (this crate enables serde_json's `float_roundtrip`; an
//! implementer in another language should use an exact parser too, or a
//! setpoint can drift by one ulp). Arrays and objects are not values and
//! are a `bad_request`. `null` is a value (the device refuses it per
//! channel, as it would when called directly).
//!
//! A JSON object that names a member twice is read with the last value
//! winning, on both ends (serde_json's behaviour). Clients should not
//! send such an object; the server does not try to detect it.
//!
//! JSON has no spelling for NaN or ±∞. A non-finite [`MhsValue::Float`]
//! therefore cannot be sent: [`WireClient`] refuses it locally with
//! [`MhsError::BadValue`] before anything reaches the wire — for a whole
//! program, before *any* step of it is sent — rather than quietly encoding
//! it as `null`, which would make the device complain about the wrong
//! thing. `poll` is the one exception, because a device must be able to
//! *refuse* a non-finite tick (conformance C17) and a client that refused
//! it locally would never put that to the test: a non-finite `dt` is
//! written as one of the strings `"nan"`, `"inf"` or `"-inf"` (any letter
//! case), and the server accepts exactly those three spellings and no
//! other string — `"5"` is not a number.
//!
//! # Errors
//!
//! Every failure is a [`WireError`] with three members:
//!
//! - `kind` — a stable [`WireErrorKind`] string for implementers who do
//!   not have the Rust enum: the seven [`MhsError`] variants in
//!   snake_case (`unknown`, `safety_violation`, `grant_required`,
//!   `aborted`, `bad_value`, `not_monotonic`, `transport`), plus three
//!   protocol-level kinds:
//!
//!   | `kind` | When | `detail` |
//!   |---|---|---|
//!   | `bad_request` | the line is not UTF-8, not JSON or not an object; `id` is neither an unsigned integer nor null; `method` is missing or not a string; a member is unexpected; a parameter is missing, extra or wrongly typed | `Transport(message)` |
//!   | `method_not_found` | the method is not one of the table above | `Transport(message)` |
//!   | `forbidden` | `disturb` on a server that does not allow fault injection | `Transport(message)` |
//!
//! - `message` — the `Display` of the error (or, for a protocol-level
//!   error, the explanation).
//! - `detail` — the [`MhsError`] itself as serde serializes it (externally
//!   tagged), so a Rust client rebuilds the exact variant with its
//!   payloads. The shapes: `{"SafetyViolation": ["dev:channel", "why"]}`
//!   (two strings; `GrantRequired`, `Unknown`, `Aborted`, `BadValue` and
//!   `Transport` carry one string each, e.g. `{"Unknown": "dev:channel"}`),
//!   and `"NotMonotonic"` (a bare string, no payload). A client that
//!   cannot make sense of `detail` falls back to `Transport(message)`.
//!
//! A response to an unparseable line carries `"id": null` — and so does a
//! parseable line whose `id` is not an unsigned integer; otherwise the
//! response echoes the request's id.
//!
//! # Examples
//!
//! Each example is one request line and the response a fresh
//! [`MockMHS`](crate::mhs::mock::MockMHS) lab gives it; where two
//! requests share an example they share a server. `tests/wire.rs` feeds
//! these exact lines to the server, so they cannot drift.
//!
//! `discover`:
//!
//! ```text
//! {"id":1,"method":"discover","params":{}}
//! {"id":1,"ok":true,"result":["mock-arm-01","mock-incubator-01","mock-laser-01","mock-microscope-01","mock-plate-handler-01","mock-thermal-01"]}
//! ```
//!
//! `manifest` (the result is the device's manifest, elided here; its shape
//! is `schemas/mhs-device-manifest.schema.json`):
//!
//! ```text
//! {"id":2,"method":"manifest","params":{"device":"mock-thermal-01"}}
//! {"id":2,"ok":true,"result":{"device_id":"mock-thermal-01","model":"MockBath T1","firmware":"0.1.0-mock", ...}}
//! ```
//!
//! `read`:
//!
//! ```text
//! {"id":3,"method":"read","params":{"device":"mock-thermal-01","channel":"bath.temperature"}}
//! {"id":3,"ok":true,"result":{"device":"mock-thermal-01","channel":"bath.temperature","value":22.0,"t":0.0}}
//! ```
//!
//! `write`, in range and then out of range:
//!
//! ```text
//! {"id":4,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":37.5}}
//! {"id":4,"ok":true,"result":{"device":"mock-thermal-01","channel":"bath.setpoint","value":37.5,"t":0.0}}
//! {"id":5,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":250.0}}
//! {"id":5,"ok":false,"error":{"kind":"safety_violation","message":"safety violation on mock-thermal-01:bath.setpoint: value Float(250.0) outside declared range (0.0, 100.0)","detail":{"SafetyViolation":["mock-thermal-01:bath.setpoint","value Float(250.0) outside declared range (0.0, 100.0)"]}}}
//! ```
//!
//! `run_program` whose second step is refused — the device answers with a
//! receipt, not an error, because a failed program is a result the caller
//! must read:
//!
//! ```text
//! {"id":6,"method":"run_program","params":{"steps":[{"device":"mock-thermal-01","channel":"pump.duty","value":50},{"device":"mock-thermal-01","channel":"bath.setpoint","value":200.0}]}}
//! {"id":6,"ok":true,"result":{"accepted_steps":1,"completed":false,"abort_reason":"safety violation on mock-thermal-01:bath.setpoint: value Float(200.0) outside declared range (0.0, 100.0)"}}
//! ```
//!
//! `abort`:
//!
//! ```text
//! {"id":7,"method":"abort","params":{"device":"mock-thermal-01","reason":"operator: door open"}}
//! {"id":7,"ok":true,"result":{"device":"mock-thermal-01","reason":"operator: door open","latched":true}}
//! ```
//!
//! `hold_grant` and `release_grant`:
//!
//! ```text
//! {"id":8,"method":"hold_grant","params":{"device":"mock-arm-01","channel":"gripper.cmd"}}
//! {"id":8,"ok":true,"result":null}
//! {"id":9,"method":"release_grant","params":{"device":"mock-arm-01","channel":"gripper.cmd"}}
//! {"id":9,"ok":true,"result":null}
//! ```
//!
//! `poll`, and a non-finite tick refused by the device:
//!
//! ```text
//! {"id":10,"method":"poll","params":{"dt":0.5}}
//! {"id":10,"ok":true,"result":0.5}
//! {"id":11,"method":"poll","params":{"dt":"nan"}}
//! {"id":11,"ok":false,"error":{"kind":"not_monotonic","message":"clock only advances","detail":"NotMonotonic"}}
//! ```
//!
//! `disturb` — first on a server that allows fault injection (after the
//! `poll` above, so `t` is 0.5), then on one that does not:
//!
//! ```text
//! {"id":12,"method":"disturb","params":{"device":"mock-laser-01","channel":"lock.state","value":2}}
//! {"id":12,"ok":true,"result":{"device":"mock-laser-01","channel":"lock.state","value":2,"t":0.5}}
//! {"id":12,"method":"disturb","params":{"device":"mock-laser-01","channel":"lock.state","value":2}}
//! {"id":12,"ok":false,"error":{"kind":"forbidden","message":"fault injection is not allowed on this server: it was started without fault injection","detail":{"Transport":"fault injection is not allowed on this server: it was started without fault injection"}}}
//! ```
//!
//! # Limits
//!
//! [`WireServer::handle_line`] takes the line it is given, whatever its
//! length. [`serve`] reads lines itself and refuses one longer than
//! [`MAX_LINE_BYTES`] (answering `bad_request` and continuing), so a
//! client that never sends a newline cannot make the server buffer without
//! bound. Responses are never pipelined and the client never sends a
//! second request before the first is answered.

use crate::mhs::client::MhsClient;
use crate::mhs::types::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use std::fmt;
use std::io::{self, BufRead, Read, Write};

/// The longest line [`serve`] will read. A longer line is answered with a
/// `bad_request` and discarded up to its newline; the connection stays
/// usable. Sixteen times the largest line the test suite exercises, and
/// room for a program of roughly 150 000 steps.
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// The `message` of the `forbidden` error a server built with
/// [`WireServer::new`] gives `disturb`.
pub const DISTURB_FORBIDDEN: &str =
    "fault injection is not allowed on this server: it was started without fault injection";

// ──────────────────────────────────────────────────────────────────────
// Errors
// ──────────────────────────────────────────────────────────────────────

/// The stable, machine-readable class of a [`WireError`]: what a
/// non-Rust implementer switches on. Serialized as the snake_case string
/// of the variant name (`"safety_violation"`), and nothing else, so the
/// string can be pinned by a test and depended on from any language.
///
/// `#[non_exhaustive]`: a protocol-level kind may yet be added. Match
/// with a `_` arm.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WireErrorKind {
    /// Device or channel does not exist.
    Unknown,
    /// The device's safety envelope refused the value; state is unchanged.
    SafetyViolation,
    /// The channel is destructive and no interlock grant is held.
    GrantRequired,
    /// The device is latched after an abort.
    Aborted,
    /// The value is not a value the channel can take.
    BadValue,
    /// The clock only advances.
    NotMonotonic,
    /// A failure below or beside the device: io, a server that cannot be
    /// reached, a response that does not make sense.
    Transport,
    /// The request itself is malformed: not JSON, not an object, a bad
    /// `id`, a missing or non-string `method`, an unexpected member, or a
    /// parameter that is missing, extra or of the wrong type.
    BadRequest,
    /// The method is not one the server implements.
    MethodNotFound,
    /// The method exists but is not permitted on this server — today,
    /// `disturb` on a server built without fault injection.
    Forbidden,
}

impl WireErrorKind {
    /// The wire spelling of this kind (`"bad_request"`), the same string
    /// serde writes for it.
    pub fn as_str(self) -> &'static str {
        match self {
            WireErrorKind::Unknown => "unknown",
            WireErrorKind::SafetyViolation => "safety_violation",
            WireErrorKind::GrantRequired => "grant_required",
            WireErrorKind::Aborted => "aborted",
            WireErrorKind::BadValue => "bad_value",
            WireErrorKind::NotMonotonic => "not_monotonic",
            WireErrorKind::Transport => "transport",
            WireErrorKind::BadRequest => "bad_request",
            WireErrorKind::MethodNotFound => "method_not_found",
            WireErrorKind::Forbidden => "forbidden",
        }
    }

    /// The kind of an [`MhsError`]. This match is exhaustive on purpose:
    /// the day `MhsError` gains a variant, this fails to compile until the
    /// new variant has been given its wire spelling — a kind that quietly
    /// reported itself as `transport` would be a kind an agent retries.
    pub fn of(error: &MhsError) -> Self {
        match error {
            MhsError::Unknown(_) => WireErrorKind::Unknown,
            MhsError::SafetyViolation(..) => WireErrorKind::SafetyViolation,
            MhsError::GrantRequired(_) => WireErrorKind::GrantRequired,
            MhsError::Aborted(_) => WireErrorKind::Aborted,
            MhsError::BadValue(_) => WireErrorKind::BadValue,
            MhsError::NotMonotonic => WireErrorKind::NotMonotonic,
            MhsError::Transport(_) => WireErrorKind::Transport,
        }
    }
}

impl fmt::Display for WireErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An error as it travels on the wire: the `error` member of a failed
/// response.
///
/// The three members answer three different questions. `kind` is for
/// code that does not have the Rust types (Python, a shell script): one
/// stable string to switch on. `message` is for a human. `detail` is for
/// a Rust client, which rebuilds the exact [`MhsError`] — variant and
/// payloads — from it, so a program over the wire sees the same error it
/// would have seen calling the device directly.
///
/// For a protocol-level error (`bad_request`, `method_not_found`,
/// `forbidden`) there is no device error to carry, and `detail` is
/// `Transport(message)`: a Rust client receives it as the
/// [`MhsError::Transport`] the trait reserves for exactly such failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireError {
    /// The class of the failure, as a stable string.
    pub kind: WireErrorKind,
    /// For a human: the error's `Display`, or the protocol explanation.
    pub message: String,
    /// The [`MhsError`] as serde serializes it (externally tagged).
    pub detail: MhsError,
}

impl WireError {
    /// A device error ready for the wire: its kind, its `Display` and the
    /// error itself.
    pub fn from_error(error: &MhsError) -> Self {
        WireError {
            kind: WireErrorKind::of(error),
            message: error.to_string(),
            detail: error.clone(),
        }
    }

    /// A protocol-level error: one of `bad_request`, `method_not_found`
    /// or `forbidden`, explained in `message` and carried as
    /// `Transport(message)` so a Rust client still gets an [`MhsError`].
    pub fn protocol(kind: WireErrorKind, message: impl Into<String>) -> Self {
        let message = message.into();
        WireError {
            kind,
            detail: MhsError::Transport(message.clone()),
            message,
        }
    }
}

impl From<&MhsError> for WireError {
    fn from(error: &MhsError) -> Self {
        WireError::from_error(error)
    }
}

impl From<MhsError> for WireError {
    fn from(error: MhsError) -> Self {
        WireError::from_error(&error)
    }
}

// Hand-written rather than derived: `detail` is an `MhsError`, which does
// not implement `JsonSchema` (and `mhs::types` is not this module's to
// change). The schema is deliberately loose there on purpose — the
// protocol's rule is "rebuild the error from `detail`, and fall back to
// `Transport(message)` if you cannot", so any JSON is a conforming
// `detail` and the shape is documented in prose in the module docs.
impl schemars::JsonSchema for WireError {
    fn schema_name() -> String {
        "WireError".to_string()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::schema::Schema {
        use schemars::schema::{InstanceType, SchemaObject};
        let mut schema = SchemaObject {
            instance_type: Some(InstanceType::Object.into()),
            ..Default::default()
        };
        schema.metadata().description = Some(
            "An error as it travels on the wire. `detail` is the MhsError as serde \
             serializes it, externally tagged, e.g. {\"SafetyViolation\": [\"dev:channel\", \
             \"why\"]}; a client that cannot decode it falls back to Transport(message)."
                .to_string(),
        );
        let object = schema.object();
        object.required.insert("kind".to_string());
        object.properties.insert(
            "kind".to_string(),
            generator.subschema_for::<WireErrorKind>(),
        );
        object.required.insert("message".to_string());
        object.properties.insert(
            "message".to_string(),
            <String as schemars::JsonSchema>::json_schema(generator),
        );
        object.required.insert("detail".to_string());
        object
            .properties
            .insert("detail".to_string(), schemars::schema::Schema::Bool(true));
        schemars::schema::Schema::Object(schema)
    }
}

fn bad_request(message: impl Into<String>) -> WireError {
    WireError::protocol(WireErrorKind::BadRequest, message)
}

/// `steps[2]`-style context for an error that was reported inside one
/// step of a program.
fn inside(prefix: &str, error: WireError) -> WireError {
    WireError::protocol(error.kind, format!("{prefix}: {}", error.message))
}

// ──────────────────────────────────────────────────────────────────────
// Values on the wire
// ──────────────────────────────────────────────────────────────────────

/// Serde plumbing for the one member the wire encodes differently from
/// the derived form: an [`MhsValue`] as a plain JSON scalar.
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

    /// The JSON Schema of a value as every surface of this crate spells
    /// it: a scalar — a number, a string, a boolean or null — and never an
    /// array or an object, the two shapes [`MhsValue::from_json`] refuses.
    pub fn schema(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
        use schemars::schema::{InstanceType, SchemaObject, SingleOrVec, SubschemaValidation};
        let scalar = |instance_type: InstanceType| {
            schemars::schema::Schema::Object(SchemaObject {
                instance_type: Some(SingleOrVec::Single(Box::new(instance_type))),
                ..Default::default()
            })
        };
        let scalars = [
            InstanceType::Number,
            InstanceType::String,
            InstanceType::Boolean,
            InstanceType::Null,
        ]
        .into_iter()
        .map(scalar)
        .collect();
        schemars::schema::Schema::Object(SchemaObject {
            subschemas: Some(Box::new(SubschemaValidation {
                any_of: Some(scalars),
                ..Default::default()
            })),
            ..Default::default()
        })
    }
}

/// A [`Sample`] with its `value` as a plain JSON scalar — the one spelling
/// of a sample that the JSON surfaces of this crate share, so that a
/// sample reads the same on the wire ([`WireServer`], [`WireClient`]) and
/// in an MCP tool result ([`crate::mcp`]):
///
/// ```json
/// {"device":"mock-thermal-01","channel":"bath.setpoint","value":65.0,"t":10.0}
/// ```
///
/// [`Sample`] itself serializes `value` in serde's externally tagged form
/// (`{"Float": 65.0}`), which is right where a Rust type must rebuild the
/// exact enum variant and wrong for anything a human or a model reads.
/// This type has the same four members in the same order, with `value`
/// written through [`MhsValue::to_json`] and read back through
/// [`MhsValue::from_json`]; convert with the `From` impls in either
/// direction.
///
/// A mirror rather than a wrapper because serde has no way to encode one
/// member of a type differently while keeping the rest derived. The
/// mirror is held to [`Sample`] by a test that compares their members, so
/// a field added to `Sample` cannot be dropped from this spelling
/// unnoticed. The schema of `value` is written by hand (see
/// `natural::schema`): it is the one member whose JSON shape differs from
/// the declared Rust type's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SampleJson {
    /// The device the sample came from (its `device_id`).
    pub device: DeviceId,
    /// The channel that was read or written.
    pub channel: String,
    /// The channel's value after the read or write, as a plain JSON
    /// scalar: `65` is an [`MhsValue::Int`], `65.0` a
    /// [`MhsValue::Float`], and a string, a boolean or `null` map to
    /// themselves. An array or an object is not a value and is refused.
    // `serialize_with` + `deserialize_with` rather than the equivalent
    // `with = "natural"`: schemars 0.8 reads a serde `with` as the *type* to
    // describe and would fail on the module. Spelled out, the derive is free
    // to describe `value` with `natural::schema` below. Same codegen.
    #[serde(
        serialize_with = "natural::serialize",
        deserialize_with = "natural::deserialize"
    )]
    #[schemars(schema_with = "natural::schema")]
    pub value: MhsValue,
    /// Device-local monotonic time of the read or write, in seconds.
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
    fn from(wire: SampleJson) -> Self {
        Sample {
            device: wire.device,
            channel: wire.channel,
            value: wire.value,
            t: wire.t,
        }
    }
}

/// A [`Command`] as the wire carries it, borrowed from the caller's
/// command. See [`SampleJson`] for why this is a mirror.
#[derive(Serialize)]
struct CommandWire<'a> {
    device: &'a str,
    channel: &'a str,
    #[serde(with = "natural")]
    value: &'a MhsValue,
}

impl<'a> From<&'a Command> for CommandWire<'a> {
    fn from(command: &'a Command) -> Self {
        CommandWire {
            device: &command.device,
            channel: &command.channel,
            value: &command.value,
        }
    }
}

// ──────────────────────────────────────────────────────────────────────
// Server
// ──────────────────────────────────────────────────────────────────────

/// One end of a connection: answers request lines for a client.
///
/// Built with [`WireServer::new`], the server refuses `disturb`
/// (`forbidden`). Built with [`WireServer::with_faults`], it forwards
/// `disturb` to the client. Fault injection is a simulator and operator
/// affordance (assumption A-15): physics does not ask the envelope for
/// permission, so nothing an agent can reach may ever offer it. A server
/// facing real hardware, or one an agent talks to, is built with `new`.
pub struct WireServer<C: MhsClient> {
    client: C,
    allow_faults: bool,
}

impl<C: MhsClient> WireServer<C> {
    /// A server that refuses `disturb` with a `forbidden` error. This is
    /// the default because it is the safe direction: fault injection has
    /// to be switched on by someone who knows why.
    pub fn new(client: C) -> Self {
        WireServer {
            client,
            allow_faults: false,
        }
    }

    /// A server that forwards `disturb` to the client. For simulators and
    /// operator consoles only — never for a server an agent can reach.
    pub fn with_faults(client: C) -> Self {
        WireServer {
            client,
            allow_faults: true,
        }
    }

    /// The client behind the server, for everything the protocol
    /// deliberately has no method for: an operator clearing a latch
    /// (`MockMHS::clear_abort`), reading the journal, inspecting state.
    pub fn client_mut(&mut self) -> &mut C {
        &mut self.client
    }

    /// Handle one request line and return the response line, without its
    /// trailing newline; `None` for a blank line or a notification.
    ///
    /// Never panics, whatever the line holds: malformed input is answered
    /// with `bad_request` (or, for a notification, silently dropped),
    /// never propagated as a panic. The line may carry a trailing newline.
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        answer(&mut self.client, self.allow_faults, line)
    }

    /// Serve until end of input: read a line, answer it, write the
    /// response line and flush, repeat. Returns the `io::Error` that
    /// stopped the loop, or `Ok(())` when the input ended cleanly.
    pub fn serve<R: BufRead, W: Write>(&mut self, input: R, output: W) -> io::Result<()> {
        serve_loop(&mut self.client, self.allow_faults, input, output)
    }
}

/// Serve `client` until end of input, the same loop as
/// [`WireServer::serve`] for a client you keep a handle on (a
/// `&mut dyn MhsClient`, a profile the controller also holds). Pass
/// `allow_faults = false` unless this is a simulator or operator console.
pub fn serve<C, R, W>(client: &mut C, input: R, output: W, allow_faults: bool) -> io::Result<()>
where
    C: MhsClient + ?Sized,
    R: BufRead,
    W: Write,
{
    serve_loop(client, allow_faults, input, output)
}

fn serve_loop<C, R, W>(
    client: &mut C,
    allow_faults: bool,
    mut input: R,
    mut output: W,
) -> io::Result<()>
where
    C: MhsClient + ?Sized,
    R: BufRead,
    W: Write,
{
    loop {
        // Read at most one byte past the limit: a full line that ends in a
        // newline within the budget is fine; hitting the budget without
        // one means the line is too long.
        let mut bytes = Vec::new();
        let read = (&mut input)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)?;
        if read == 0 {
            return Ok(()); // clean end of input
        }
        if read > MAX_LINE_BYTES && bytes.last() != Some(&b'\n') {
            // Discard the rest of the oversized line and say so. It was
            // never parsed, so there is no id to echo.
            discard_rest_of_line(&mut input)?;
            write_line(
                &mut output,
                &failure(
                    None,
                    WireErrorKind::BadRequest,
                    format!("line is longer than {MAX_LINE_BYTES} bytes"),
                ),
            )?;
            continue;
        }
        // Strict UTF-8: a line that is not UTF-8 is not a protocol line,
        // and replacing its bad bytes would turn garbage into a request.
        let line = match String::from_utf8(bytes) {
            Ok(line) => line,
            Err(_) => {
                write_line(
                    &mut output,
                    &failure(None, WireErrorKind::BadRequest, "line is not valid UTF-8"),
                )?;
                continue;
            }
        };
        if let Some(response) = answer(client, allow_faults, &line) {
            write_line(&mut output, &response)?;
        }
    }
}

/// Throw away everything up to and including the next newline (or end of
/// input) without buffering it: a line that was already too long must not
/// be held in memory while it is being skipped. Goes through the buffer,
/// byte-precisely, so the request that follows on the same buffer is left
/// where the next iteration of the loop can read it.
fn discard_rest_of_line<R: BufRead>(input: &mut R) -> io::Result<()> {
    loop {
        let (take, done) = {
            let buffered = input.fill_buf()?;
            match buffered.iter().position(|&b| b == b'\n') {
                Some(i) => (i + 1, true),
                None => (buffered.len(), false),
            }
        };
        input.consume(take);
        if done || take == 0 {
            return Ok(()); // reached the newline, or end of input
        }
    }
}

fn write_line<W: Write>(output: &mut W, line: &str) -> io::Result<()> {
    output.write_all(line.as_bytes())?;
    output.write_all(b"\n")?;
    output.flush()
}

#[derive(Serialize)]
struct Request<'a> {
    id: u64,
    method: &'a str,
    params: Value,
}

/// A successful result, typed. Serialized as the value inside whichever
/// variant holds it (`#[serde(untagged)]`), so each result is written by
/// its own serde impl — members in declaration order, exactly the crate's
/// JSON for that type — rather than through a `serde_json::Value`, whose
/// members come out reordered.
#[derive(Serialize)]
#[serde(untagged)]
enum Outcome {
    Null,
    Clock(f64),
    Devices(Vec<DeviceId>),
    Manifest(DeviceManifest),
    Sample(SampleJson),
    Program(ProgramReceipt),
    Abort(AbortReceipt),
    Preflight(PreflightReport),
}

/// A response as the wire carries it: `id`, `ok`, and either `result` or
/// `error` — never both, never neither.
#[derive(Serialize)]
struct Response {
    id: Option<u64>,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Outcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<WireError>,
}

/// What the wire says if a response cannot be encoded. It cannot happen
/// for the types this module puts in a response, but a response is always
/// owed, so there is no `unwrap` on the encoding path.
const ENCODING_FAILED: &str = concat!(
    r#"{"id":null,"ok":false,"error":{"kind":"transport","message":"wire: response could not be encoded","#,
    r#""detail":{"Transport":"wire: response could not be encoded"}}}"#
);

fn encode(response: &Response) -> String {
    serde_json::to_string(response).unwrap_or_else(|e| {
        serde_json::to_string(&Response {
            id: None,
            ok: false,
            result: None,
            error: Some(WireError::protocol(
                WireErrorKind::Transport,
                format!("wire: response could not be encoded: {e}"),
            )),
        })
        .unwrap_or_else(|_| ENCODING_FAILED.to_string())
    })
}

/// What a malformed line draws: its error when it asked for one, and
/// nothing at all when it was a notification. The line was still read and,
/// if it was executable, acted on — the silence is the contract, so an
/// error can never be the one extra line that desyncs the stream.
fn owed(id: Option<u64>, kind: WireErrorKind, message: impl Into<String>) -> Option<String> {
    id.map(|id| failure(Some(id), kind, message))
}

/// The response line for a protocol-level failure.
fn failure(id: Option<u64>, kind: WireErrorKind, message: impl Into<String>) -> String {
    encode(&Response {
        id,
        ok: false,
        result: None,
        error: Some(WireError::protocol(kind, message)),
    })
}

/// Parse one line, act on it, and encode its response; `None` for a blank
/// line or a notification. Validation runs in a fixed order so the same
/// malformed line always gets the same answer: JSON, object, `id`,
/// unexpected members, `method`, `params`, then the method's own
/// parameters — all before the client is called.
///
/// The `id` is what decides whether an answer is owed, so once it has been
/// read every failure goes through [`owed`]: a request is answered even
/// when it is broken, a notification never is. The only failures answered
/// with a null id are the framing failures before the id could be read at
/// all — a line that is not JSON, not an object, not UTF-8, too long, or
/// carrying an `id` that is neither an unsigned integer nor null. Those
/// cannot be told from a request, and a client that cannot be identified
/// is exactly the one that needs telling.
fn answer<C: MhsClient + ?Sized>(client: &mut C, allow_faults: bool, line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }

    let parsed = match serde_json::from_str::<Value>(line) {
        Ok(parsed) => parsed,
        Err(e) => {
            return Some(failure(
                None,
                WireErrorKind::BadRequest,
                format!("line is not JSON: {e}"),
            ))
        }
    };
    let mut request = match parsed {
        Value::Object(request) => request,
        other => {
            return Some(failure(
                None,
                WireErrorKind::BadRequest,
                format!(
                    "request must be a JSON object, not {}",
                    json_type_name(&other)
                ),
            ))
        }
    };

    // The id decides whether a response is owed at all, so it comes first.
    // An id that is neither an unsigned integer nor null cannot be echoed.
    let id = match request.remove("id") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_u64() {
            Some(id) => Some(id),
            None => {
                return Some(failure(
                    None,
                    WireErrorKind::BadRequest,
                    "`id` must be an unsigned integer or null",
                ))
            }
        },
    };
    if let Some(unexpected) = request
        .keys()
        .find(|key| !matches!(key.as_str(), "method" | "params"))
    {
        return owed(
            id,
            WireErrorKind::BadRequest,
            format!("request has an unexpected member `{unexpected}`"),
        );
    }
    let method = match request.remove("method") {
        Some(Value::String(method)) => method,
        Some(other) => {
            return owed(
                id,
                WireErrorKind::BadRequest,
                format!("`method` must be a string, not {}", json_type_name(&other)),
            )
        }
        None => return owed(id, WireErrorKind::BadRequest, "request has no `method`"),
    };
    let mut params = match request.remove("params") {
        None => Map::new(),
        Some(Value::Object(params)) => params,
        Some(other) => {
            return owed(
                id,
                WireErrorKind::BadRequest,
                format!("`params` must be an object, not {}", json_type_name(&other)),
            )
        }
    };

    let outcome = dispatch(client, allow_faults, &method, &mut params);
    // A notification is acted on above and never answered, whatever
    // happened: not even an error may come back for it.
    id.map(|id| match outcome {
        Ok(result) => encode(&Response {
            id: Some(id),
            ok: true,
            result: Some(result),
            error: None,
        }),
        Err(error) => encode(&Response {
            id: Some(id),
            ok: false,
            result: None,
            error: Some(error),
        }),
    })
}

/// Call the client for one method with already-validated parameters, or
/// report a `bad_request` that names the first parameter that is not as
/// the method needs. Parameters are checked — extra ones first, then each
/// required one in order — before the client is touched.
fn dispatch<C: MhsClient + ?Sized>(
    client: &mut C,
    allow_faults: bool,
    method: &str,
    params: &mut Map<String, Value>,
) -> Result<Outcome, WireError> {
    match method {
        "discover" => {
            only(params, &[])?;
            Ok(Outcome::Devices(client.discover()?))
        }
        "manifest" => {
            only(params, &["device"])?;
            let device = string_param(params, "device")?;
            Ok(Outcome::Manifest(client.manifest(&device)?))
        }
        "read" => {
            only(params, &["device", "channel"])?;
            let (device, channel) = target(params)?;
            Ok(Outcome::Sample(SampleJson::from(
                &client.read(&device, &channel)?,
            )))
        }
        "write" => {
            only(params, &["device", "channel", "value"])?;
            let (device, channel) = target(params)?;
            let value = value_param(params, "value")?;
            Ok(Outcome::Sample(SampleJson::from(
                &client.write(&device, &channel, value)?,
            )))
        }
        "run_program" => {
            only(params, &["steps"])?;
            let steps = steps_param(params)?;
            Ok(Outcome::Program(client.run_program(steps)?))
        }
        "abort" => {
            only(params, &["device", "reason"])?;
            let device = string_param(params, "device")?;
            let reason = string_param(params, "reason")?;
            Ok(Outcome::Abort(client.abort(&device, &reason)?))
        }
        "hold_grant" => {
            only(params, &["device", "channel"])?;
            let (device, channel) = target(params)?;
            client.hold_grant(&device, &channel)?;
            Ok(Outcome::Null)
        }
        "release_grant" => {
            only(params, &["device", "channel"])?;
            let (device, channel) = target(params)?;
            client.release_grant(&device, &channel)?;
            Ok(Outcome::Null)
        }
        "poll" => {
            only(params, &["dt"])?;
            let dt = dt_param(params)?;
            // A clock that is not finite has no JSON spelling and is
            // written as `null`, which a client reports as a transport
            // fault rather than a time.
            Ok(Outcome::Clock(client.poll(dt)?))
        }
        "preflight" => {
            only(params, &["device", "channel", "value"])?;
            let (device, channel) = target(params)?;
            let value = value_param(params, "value")?;
            Ok(Outcome::Preflight(
                client.preflight(&device, &channel, value)?,
            ))
        }
        "disturb" => {
            // Policy before shape: the answer does not depend on the
            // parameters, and a caller told `forbidden` stops trying.
            if !allow_faults {
                return Err(WireError::protocol(
                    WireErrorKind::Forbidden,
                    DISTURB_FORBIDDEN,
                ));
            }
            only(params, &["device", "channel", "value"])?;
            let (device, channel) = target(params)?;
            let value = value_param(params, "value")?;
            Ok(Outcome::Sample(SampleJson::from(
                &client.disturb(&device, &channel, value)?,
            )))
        }
        unknown => Err(WireError::protocol(
            WireErrorKind::MethodNotFound,
            format!("unknown method `{unknown}`"),
        )),
    }
}

/// `params` may hold nothing but `allowed`.
fn only(params: &Map<String, Value>, allowed: &[&str]) -> Result<(), WireError> {
    match params.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(unexpected) => Err(bad_request(format!("unknown parameter `{unexpected}`"))),
        None => Ok(()),
    }
}

/// Take the parameter `key` out of `params`; its absence is reported.
fn take(params: &mut Map<String, Value>, key: &str) -> Result<Value, WireError> {
    params
        .remove(key)
        .ok_or_else(|| bad_request(format!("missing parameter `{key}`")))
}

fn string_param(params: &mut Map<String, Value>, key: &str) -> Result<String, WireError> {
    match take(params, key)? {
        Value::String(s) => Ok(s),
        other => Err(bad_request(format!(
            "parameter `{key}` must be a string, not {}",
            json_type_name(&other)
        ))),
    }
}

/// A `value` parameter, decoded with [`MhsValue::from_json`]. Anything
/// that is not a scalar — an array, an object — is refused here as a
/// malformed request rather than passed to the device.
fn value_param(params: &mut Map<String, Value>, key: &str) -> Result<MhsValue, WireError> {
    MhsValue::from_json(take(params, key)?)
        .map_err(|e| bad_request(format!("parameter `{key}` is not a value: {e}")))
}

/// `device` and `channel`, in that order.
fn target(params: &mut Map<String, Value>) -> Result<(DeviceId, String), WireError> {
    let device = string_param(params, "device")?;
    let channel = string_param(params, "channel")?;
    Ok((device, channel))
}

/// The non-finite spellings `dt` accepts, in any letter case. Nothing
/// else that is a string is a number.
const NON_FINITE_DT: [(&str, f64); 3] = [
    ("nan", f64::NAN),
    ("inf", f64::INFINITY),
    ("-inf", f64::NEG_INFINITY),
];

/// The `dt` of `poll`: a JSON number, or one of the non-finite spellings
/// the module docs define. A numeric string such as `"5"` is refused — a
/// coercion nobody asked for is a coercion nobody can audit.
fn dt_param(params: &mut Map<String, Value>) -> Result<f64, WireError> {
    match take(params, "dt")? {
        Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| bad_request("parameter `dt` is out of range")),
        Value::String(s) => NON_FINITE_DT
            .iter()
            .find(|(spelling, _)| s.eq_ignore_ascii_case(spelling))
            .map(|(_, dt)| *dt)
            .ok_or_else(|| {
                bad_request(format!(
                    "parameter `dt` must be a number, or one of \"nan\", \"inf\", \"-inf\"; got {s:?}"
                ))
            }),
        other => Err(bad_request(format!(
            "parameter `dt` must be a number, not {}",
            json_type_name(&other)
        ))),
    }
}

/// The `steps` of `run_program`: every step is checked before any of them
/// runs, and a fault says which step it is in.
fn steps_param(params: &mut Map<String, Value>) -> Result<Vec<Command>, WireError> {
    let steps = match take(params, "steps")? {
        Value::Array(steps) => steps,
        other => {
            return Err(bad_request(format!(
                "parameter `steps` must be an array, not {}",
                json_type_name(&other)
            )))
        }
    };
    let mut commands = Vec::with_capacity(steps.len());
    for (i, step) in steps.into_iter().enumerate() {
        let at = format!("`steps[{i}]`");
        let mut step = match step {
            Value::Object(step) => step,
            other => {
                return Err(bad_request(format!(
                    "{at} must be an object, not {}",
                    json_type_name(&other)
                )))
            }
        };
        only(&step, &["device", "channel", "value"]).map_err(|e| inside(&at, e))?;
        let device = string_param(&mut step, "device").map_err(|e| inside(&at, e))?;
        let channel = string_param(&mut step, "channel").map_err(|e| inside(&at, e))?;
        let value = value_param(&mut step, "value").map_err(|e| inside(&at, e))?;
        commands.push(Command {
            device,
            channel,
            value,
        });
    }
    Ok(commands)
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

// ──────────────────────────────────────────────────────────────────────
// Client
// ──────────────────────────────────────────────────────────────────────

/// The other end of a connection: a [`MhsClient`] that writes one request
/// line, reads one response line, and returns what the server's client
/// returned.
///
/// Strictly stop-and-wait: a call sends its request and does not return
/// until the response arrives, and ids start at 1 and increment by one so
/// the server's answer can be checked against the request it answers. A
/// response with another id, a response that is not JSON, a connection
/// that closes before the answer, a result that does not decode — each
/// is an [`MhsError::Transport`], never a panic and never a silently
/// wrong value.
///
/// Errors come back as the variant the device produced: the server sends
/// the error itself as `detail`, and the client rebuilds it from there.
/// When `detail` is missing or cannot be decoded, the client falls back
/// to `Transport(message)`.
pub struct WireClient<R: BufRead, W: Write> {
    reader: R,
    writer: W,
    next_id: u64,
}

impl<R: BufRead, W: Write> WireClient<R, W> {
    /// A client reading responses from `reader` and writing requests to
    /// `writer`. The first request has id 1.
    pub fn new(reader: R, writer: W) -> Self {
        WireClient {
            reader,
            writer,
            next_id: 1,
        }
    }

    /// One request/response round trip: send `method` with `params` and
    /// return the `result` member of a successful response.
    ///
    /// `params` go on the wire as given. The trait methods on this type
    /// additionally never write a request they know the server must
    /// refuse: a non-finite [`MhsValue::Float`] in a value is refused
    /// locally with [`MhsError::BadValue`] before anything is sent (see
    /// "Values" in the module docs).
    pub fn call(&mut self, method: &str, params: Value) -> MhsResult<Value> {
        let id = self.next_id()?;
        let request = Request { id, method, params };
        let mut line = serde_json::to_string(&request)
            .map_err(|e| MhsError::Transport(format!("wire: request could not be encoded: {e}")))?;
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        self.writer.flush()?;
        interpret(id, self.read_response()?)
    }

    /// Ids count up from 1. The space is 2^64 requests wide; exhausting
    /// it is reported, not wrapped — a reused id could match a stale
    /// response.
    fn next_id(&mut self) -> MhsResult<u64> {
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .ok_or_else(|| MhsError::Transport("wire: request ids exhausted".into()))?;
        Ok(id)
    }

    /// Read exactly one response line, never more than
    /// [`MAX_LINE_BYTES`] bytes of it: a server that never sends a
    /// newline must not be able to grow the client's memory without bound.
    /// End of input before any byte is the connection closing; anything
    /// else that goes wrong reading is an io error, and both are reported
    /// as [`MhsError::Transport`].
    fn read_response(&mut self) -> MhsResult<Value> {
        let mut bytes = Vec::new();
        let read = (&mut self.reader)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)?;
        if read == 0 {
            return Err(MhsError::Transport("wire: connection closed".into()));
        }
        if bytes.len() > MAX_LINE_BYTES && bytes.last() != Some(&b'\n') {
            return Err(MhsError::Transport(format!(
                "wire: response line is longer than {MAX_LINE_BYTES} bytes"
            )));
        }
        let line = String::from_utf8(bytes)
            .map_err(|_| MhsError::Transport("wire: response is not UTF-8".into()))?;
        serde_json::from_str(line.trim())
            .map_err(|e| MhsError::Transport(format!("wire: response is not JSON: {e}")))
    }

    /// [`Self::call`], then decode the `result` into `T`. A result of the
    /// wrong shape is a transport fault — a server that answers `read`
    /// with something that is not a sample has misbehaved, and returning
    /// a default would hide it.
    fn decode<T: serde::de::DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
        what: &str,
    ) -> MhsResult<T> {
        let result = self.call(method, params)?;
        serde_json::from_value(result)
            .map_err(|e| MhsError::Transport(format!("wire: result is not {what}: {e}")))
    }

    fn sample(&mut self, method: &str, params: Value) -> MhsResult<Sample> {
        let result = self.call(method, params)?;
        let json: SampleJson = serde_json::from_value(result)
            .map_err(|e| MhsError::Transport(format!("wire: result is not a sample: {e}")))?;
        Ok(json.into())
    }

    fn null(&mut self, method: &str, params: Value) -> MhsResult<()> {
        match self.call(method, params)? {
            Value::Null => Ok(()),
            other => Err(MhsError::Transport(format!(
                "wire: {method} answered with {}, not null",
                json_type_name(&other)
            ))),
        }
    }
}

/// Check a response against the request it claims to answer, and turn it
/// into the client's view: the `result`, or the rebuilt error.
fn interpret(id: u64, response: Value) -> MhsResult<Value> {
    let response = match response {
        Value::Object(response) => response,
        _ => {
            return Err(MhsError::Transport(
                "wire: response is not a JSON object".into(),
            ))
        }
    };
    match response.get("id").and_then(Value::as_u64) {
        Some(got) if got == id => {}
        _ => return Err(MhsError::Transport("wire: response id mismatch".into())),
    }
    match response.get("ok").and_then(Value::as_bool) {
        Some(true) => response
            .get("result")
            .cloned()
            .ok_or_else(|| MhsError::Transport("wire: response has no `result` member".into())),
        Some(false) => Err(rebuild(response.get("error"))),
        _ => Err(MhsError::Transport(
            "wire: response has no boolean `ok` member".into(),
        )),
    }
}

/// The error a failed response carries, rebuilt as the [`MhsError`] the
/// server's client produced. `detail` is the error itself; without it, or
/// when it cannot be decoded, the server's `message` is the best account
/// of what went wrong and is returned as `Transport(message)`.
fn rebuild(error: Option<&Value>) -> MhsError {
    let message = error
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("wire: server returned an error without a message")
        .to_string();
    error
        .and_then(|e| e.get("detail"))
        .and_then(|detail| serde_json::from_value::<MhsError>(detail.clone()).ok())
        .unwrap_or(MhsError::Transport(message))
}

/// The reason a non-finite [`MhsValue::Float`] is refused locally.
const NON_FINITE: &str = "NaN and infinities have no JSON form; the wire cannot carry them";

fn refuse_non_finite(where_: &str, value: &MhsValue) -> MhsResult<()> {
    match value {
        MhsValue::Float(f) if !f.is_finite() => {
            Err(MhsError::BadValue(format!("{where_}: {f} {NON_FINITE}")))
        }
        _ => Ok(()),
    }
}

/// A number for the wire, or — for `dt` only — its non-finite spelling.
fn number_or_spelling(x: f64) -> Value {
    match Number::from_f64(x) {
        Some(n) => Value::Number(n),
        None => Value::String(if x.is_nan() {
            "nan".to_string()
        } else if x > 0.0 {
            "inf".to_string()
        } else {
            "-inf".to_string()
        }),
    }
}

impl<R: BufRead, W: Write> MhsClient for WireClient<R, W> {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.decode("discover", serde_json::json!({}), "a list of device ids")
    }

    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.decode(
            "manifest",
            serde_json::json!({ "device": device }),
            "a device manifest",
        )
    }

    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.sample(
            "read",
            serde_json::json!({ "device": device, "channel": channel }),
        )
    }

    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        refuse_non_finite(&format!("{device}:{channel}"), &value)?;
        self.sample(
            "write",
            serde_json::json!({ "device": device, "channel": channel, "value": value.to_json() }),
        )
    }

    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        // Every step is checked and encoded before the request is written,
        // so a program with one unsendable step reaches no device at all —
        // unlike a direct call, where the device would run the steps
        // before it and then abort. Nothing partial is the safer half of
        // that difference.
        let steps = steps
            .iter()
            .enumerate()
            .map(|(i, step)| {
                refuse_non_finite(
                    &format!("step {i} ({}:{})", step.device, step.channel),
                    &step.value,
                )?;
                Ok(serde_json::to_value(CommandWire::from(step))?)
            })
            .collect::<MhsResult<Vec<_>>>()?;
        self.decode(
            "run_program",
            serde_json::json!({ "steps": steps }),
            "a program receipt",
        )
    }

    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        self.decode(
            "abort",
            serde_json::json!({ "device": device, "reason": reason }),
            "an abort receipt",
        )
    }

    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.null(
            "hold_grant",
            serde_json::json!({ "device": device, "channel": channel }),
        )
    }

    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.null(
            "release_grant",
            serde_json::json!({ "device": device, "channel": channel }),
        )
    }

    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        let clock = self.call("poll", serde_json::json!({ "dt": number_or_spelling(dt) }))?;
        clock
            .as_f64()
            .ok_or_else(|| MhsError::Transport("wire: poll result is not a number".into()))
    }

    fn preflight(
        &mut self,
        device: &DeviceId,
        channel: &str,
        value: MhsValue,
    ) -> MhsResult<PreflightReport> {
        refuse_non_finite(&format!("{device}:{channel}"), &value)?;
        self.decode(
            "preflight",
            serde_json::json!({ "device": device, "channel": channel, "value": value.to_json() }),
            "a preflight report",
        )
    }

    fn disturb(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        refuse_non_finite(&format!("{device}:{channel}"), &value)?;
        self.sample(
            "disturb",
            serde_json::json!({ "device": device, "channel": channel, "value": value.to_json() }),
        )
    }
}
