//! Runnable scenarios: typed step files that drive a [`QuiltMhsAdapter`]
//! and assert what the machine did. (Round 2.)
//!
//! The eight files in `examples/` are the executable cookbook. Each is a
//! [`Scenario`] that runs to its last step against the mock lab (or, for
//! `abort_recovery`, the demo quilt sheet), and `tests/scenarios.rs` fails
//! when any of them stops passing. An example that cannot be run is a lie;
//! this module is what keeps the examples honest.
//!
//! # The file
//!
//! A scenario is JSON with a `$type` of `"Scenario"`, a name, an optional
//! description and transport, and an ordered list of steps:
//!
//! ```json
//! {
//!   "$type": "Scenario",
//!   "name": "bath to 65 degC",
//!   "description": "The announcement's own read/write example.",
//!   "transport": "mock",
//!   "steps": [
//!     { "op": "bind_device", "cell": "set",  "device": "mock-thermal-01", "channel": "bath.setpoint" },
//!     { "op": "bind_device", "cell": "temp", "device": "mock-thermal-01", "channel": "bath.temperature" },
//!     { "op": "view",  "cell": "temp", "expect": { "near": [22.0, 0.001] } },
//!     { "op": "effect", "cell": "set", "value": 65.0 },
//!     { "op": "tick",  "dt": 60.0 },
//!     { "op": "view",  "cell": "temp", "expect": { "near": [62.859, 0.01] } }
//!   ]
//! }
//! ```
//!
//! Every step is one quilt opcode or one MHS primitive:
//!
//! | `op` | what it does |
//! |---|---|
//! | `bind` | [`bind`](crate::controller::QuiltMhsAdapter::bind): a local cell takes a value |
//! | `bind_device` | [`bind_to_device`](crate::controller::QuiltMhsAdapter::bind_to_device): a cell becomes the address of a device channel. The manifest is fetched and validated first, so a device the transport has not discovered, or a channel the device does not have, fails here with `unknown` |
//! | `link` | [`link`](crate::controller::QuiltMhsAdapter::link): `from → to` |
//! | `grant` | [`grant`](crate::controller::QuiltMhsAdapter::grant): a cell — which must already exist — holds the interlock on a destructive channel |
//! | `effect` | [`effect`](crate::controller::QuiltMhsAdapter::effect): a cell takes a value, written through to the device when the cell is device-bound |
//! | `view` | [`view`](crate::controller::QuiltMhsAdapter::view): read a cell |
//! | `tick` | [`tick`](crate::controller::QuiltMhsAdapter::tick): advance the clock by `dt` seconds and run the devices' own loops |
//! | `program` | [`run_program`](crate::controller::QuiltMhsAdapter::run_program): a code file — the device runs the steps itself, all-or-abort |
//! | `disturb` | [`disturb`](crate::mhs::client::MhsClient::disturb): the world acts on a channel without asking the envelope. A transport facing real hardware refuses it, and the step fails saying so |
//! | `abort` | [`abort`](crate::mhs::client::MhsClient::abort): latch a device against further writes |
//! | `forget` | [`forget`](crate::controller::QuiltMhsAdapter::forget): remove a cell and every trace of it — links, grants, and (when it held the last grant on a device) the device, which is aborted |
//!
//! Values are natural JSON (`65.0`, `true`, `"A1"`) and are converted with
//! [`MhsValue::from_json`] when the step runs; a value that is not an MHS
//! value (an array, an object) fails the step with `bad_value`.
//!
//! # What makes a scenario pass
//!
//! Steps run in order. The first step that fails ends the run and fails the
//! scenario; every later step is reported as not run. A step fails when the
//! adapter or the transport returns an error, when a `disturb` is refused,
//! or when an expectation is not met.
//!
//! `effect` and `view` take an `expect` on the resulting value:
//! `{"eq": <json>}` (compared after [`MhsValue::from_json`], so the
//! spelling is kept: `37` is `Int(37)`, `37.0` is `Float(37.0)`, and the
//! two are not equal — prefer `near` for numbers), `{"near": [target,
//! tolerance]}`, `{"gte": n}` and `{"lte": n}` (a non-numeric actual is
//! never near, never ≥, never ≤), or `{"error": kind}`, which inverts the
//! step: it passes only when the step FAILS with that [`ErrorKind`] and
//! fails when the step succeeds or fails with another kind. That is how a
//! scenario states a refusal as a fact worth testing — "250° on this joint
//! is a safety violation", "the gripper needs a grant".
//!
//! # Running one
//!
//! ```
//! use quilt_mhs::mhs::scenario::{self, Scenario};
//!
//! let json = r#"
//! {
//!   "$type": "Scenario",
//!   "name": "bath to 65 degC",
//!   "transport": "mock",
//!   "steps": [
//!     { "op": "bind_device", "cell": "set",  "device": "mock-thermal-01", "channel": "bath.setpoint" },
//!     { "op": "bind_device", "cell": "temp", "device": "mock-thermal-01", "channel": "bath.temperature" },
//!     { "op": "view",   "cell": "temp", "expect": { "near": [22.0, 0.001] } },
//!     { "op": "effect", "cell": "set",  "value": 65.0 },
//!     { "op": "tick",   "dt": 60.0 },
//!     { "op": "view",   "cell": "temp", "expect": { "near": [62.859, 0.01] } }
//!   ]
//! }
//! "#;
//! let scenario: Scenario = serde_json::from_str(json).unwrap();
//! let mut adapter = scenario::adapter_for(scenario.transport).unwrap();
//! let report = scenario::run(&mut adapter, &scenario);
//! assert!(report.passed, "{report}");
//! ```
//!
//! [`run_file`] does the same from a path: load, build the adapter for the
//! file's `transport`, run. A scenario already loaded, or built in Rust,
//! runs against any adapter with [`run`] — which is how the same file is
//! replayed over the wire protocol or against a real SDK.

use crate::controller::QuiltMhsAdapter;
use crate::device::QuiltDeviceProfile;
use crate::mhs::client::MhsClient;
use crate::mhs::mock::MockMHS;
use crate::mhs::types::*;
use schemars::schema::{ArrayValidation, InstanceType, ObjectValidation, Schema, SchemaObject};
use schemars::JsonSchema;
use serde::de::{Error as _, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::fmt;
use std::path::Path;

// ──────────────────────────────────────────────────────────────────────
// The file format
// ──────────────────────────────────────────────────────────────────────

/// The `$type` discriminator every scenario file carries. Exactly one
/// value is accepted, `"Scenario"`; anything else (`"Program"`, a missing
/// field) is a load error that names the offending value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum ScenarioTag {
    /// A runnable scenario — the only kind of file this module loads.
    Scenario,
}

/// Is `value` a scenario file — a JSON object whose `$type` is
/// `"Scenario"`? A cheap check for a loader that dispatches on `$type`
/// before committing to a full parse.
pub fn is_scenario(value: &Value) -> bool {
    value.get("$type").and_then(Value::as_str) == Some("Scenario")
}

/// The transport a scenario runs on when it is loaded from a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    /// The six-device mock lab, [`MockMHS::new()`]: arm, bath, incubator,
    /// microscope, plate handler, laser. The default.
    #[default]
    Mock,
    /// The demo quilt sheet, [`QuiltDeviceProfile::demo`] with the device
    /// id `quilt-demo`: one device that is a live sheet. It has no fault
    /// injection, so a `disturb` step fails on it.
    QuiltDemo,
}

/// One runnable scenario: the file format behind `examples/*.json`.
///
/// Built from JSON with serde (the `$type` field must be `"Scenario"`,
/// every `op` and field name must be spelled exactly, unknown fields are
/// refused) or in Rust with a struct literal. [`run`] executes it;
/// [`run_file`] loads and executes it in one call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    /// The `$type` discriminator: always [`ScenarioTag::Scenario`].
    #[serde(rename = "$type")]
    pub tag: ScenarioTag,
    /// A short title, printed as the first line of the report.
    pub name: String,
    /// What the scenario shows and what its numbers mean. Empty by
    /// default; the examples keep it honest and specific.
    #[serde(default)]
    pub description: String,
    /// Which transport [`adapter_for`] builds when the file is run. A
    /// scenario run through [`run`] uses whatever adapter it is given.
    #[serde(default)]
    pub transport: Transport,
    /// The steps, run in order. The first failure stops the run.
    pub steps: Vec<Step>,
}

/// One step of a [`Scenario`], tagged by `op`. Every variant is a struct
/// variant with named fields and no unknown fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    /// BIND a local cell to a value.
    Bind {
        /// The cell to create.
        cell: String,
        /// The value it takes, as natural JSON.
        value: Value,
    },
    /// BIND a cell to a device channel. Fetches and validates the
    /// device's manifest, so an undiscovered device or an unknown channel
    /// fails here; a writable channel makes the cell EFFECT-capable, a
    /// readable-only one a VIEW cell.
    BindDevice {
        /// The cell to create.
        cell: String,
        /// The device the channel lives on (its `device_id`).
        device: DeviceId,
        /// The channel on that device.
        channel: String,
        /// Hands (curators) the cell serves — super-relevance
        /// bookkeeping, no effect on what the step does. Empty by default.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hands: Vec<String>,
    },
    /// LINK `from → to`. An endpoint that does not exist yet is bound to
    /// `Null`.
    Link {
        /// The source cell.
        from: String,
        /// The target cell.
        to: String,
    },
    /// Hold the interlock on a destructive channel, attributed to a cell.
    /// The cell must already exist (bind it first): a grant held by a name
    /// that is not a cell could never be FORGOTTEN, and the adapter
    /// refuses it with `unknown`.
    Grant {
        /// The cell that holds the grant — it must be a live cell.
        cell: String,
        /// The device the channel lives on.
        device: DeviceId,
        /// The destructive channel the grant covers.
        channel: String,
    },
    /// EFFECT: make a cell take a value, written through to the device
    /// when the cell is device-bound and propagated along links. The
    /// device enforces its envelope: an out-of-range value is
    /// `safety_violation`, a destructive channel without a grant is
    /// `grant_required`.
    Effect {
        /// The cell to effect.
        cell: String,
        /// The value it takes, as natural JSON.
        value: Value,
        /// What to check afterwards. When absent the step passes as soon
        /// as the effect lands.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect: Option<Expect>,
    },
    /// VIEW: read a cell — a live device reading for a device-bound cell,
    /// the local value otherwise. Pure: never mutates the device.
    View {
        /// The cell to read.
        cell: String,
        /// What to check on the reading. When absent the step passes as
        /// soon as the read succeeds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect: Option<Expect>,
    },
    /// TICK: advance the clock by `dt` seconds and run every device's own
    /// control loop (the mock's first-order channels relax toward their
    /// targets). `dt` must be finite and positive, else `not_monotonic`.
    Tick {
        /// Seconds to advance.
        dt: f64,
    },
    /// Run a code file: the device executes the steps itself, all-or-abort.
    /// A rejected step latches every device the program touched.
    Program {
        /// The writes, in order. Each names a device and a channel and
        /// carries a natural-JSON value.
        steps: Vec<ProgramStep>,
        /// If set, the receipt's `completed` must equal it. A program that
        /// is expected to be refused says `false` here.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect_completed: Option<bool>,
    },
    /// The world acts on a channel: the value is set without asking the
    /// envelope, the write rate or the interlock, and readable channels
    /// (a lock state, a temperature) can be reached — exactly the ones no
    /// command could write. Only simulators implement it; on a transport
    /// that cannot inject faults the step fails and says so.
    Disturb {
        /// The device the world acts on.
        device: DeviceId,
        /// The channel the world changes; it must exist on the device.
        channel: String,
        /// The value physics imposes, as natural JSON.
        value: Value,
    },
    /// Abort / emergency-stop one device. It refuses writes until an
    /// operator clears the latch — which is not a scenario step, because
    /// an agent does not unlatch its own abort. An abort on a latched
    /// device keeps the first reason.
    Abort {
        /// The device to latch.
        device: DeviceId,
        /// Why, recorded verbatim; must not be blank.
        reason: String,
    },
    /// FORGET a cell and every trace of it: its links, its grants, and —
    /// when it held the last grant on a device — that device, which is
    /// released and aborted.
    Forget {
        /// The cell to remove; it must exist.
        cell: String,
    },
}

/// One write inside a [`Step::Program`]: a [`Command`] with its `value`
/// written as natural JSON (`2.5`, `true`), like every other value in a
/// scenario. [`Command`] itself carries an [`MhsValue`], whose serde form
/// is the tagged wire shape (`{"Float": 2.5}`) — right on the wire, wrong
/// in a file people write by hand. The runner converts each step with
/// [`MhsValue::from_json`] when the program runs, so a value that is not
/// an MHS value fails the step with `bad_value`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProgramStep {
    /// The device to write (its `device_id`).
    pub device: DeviceId,
    /// The channel to write; must be in the device's `writable` list.
    pub channel: String,
    /// The value to write, as natural JSON.
    pub value: Value,
}

impl ProgramStep {
    /// This step as a [`Command`], converting `value` with
    /// [`MhsValue::from_json`].
    pub fn command(&self) -> MhsResult<Command> {
        Ok(Command {
            device: self.device.clone(),
            channel: self.channel.clone(),
            value: MhsValue::from_json(self.value.clone())?,
        })
    }
}

/// What a step's resulting value must satisfy. Written as a JSON object
/// with exactly one key: `{"eq": <json>}`, `{"near": [target, tolerance]}`,
/// `{"gte": n}`, `{"lte": n}` or `{"error": "safety_violation"}`.
///
/// The first four check a value. `eq` compares after [`MhsValue::from_json`]
/// of the expected value, which keeps the spelling — `37` is `Int(37)` and
/// `37.0` is `Float(37.0)`, and they are not equal — so `near` is the
/// sturdier choice for numbers. `near`, `gte` and `lte` need a numeric
/// actual: a boolean or a string is never near, never ≥, never ≤.
///
/// `error` is the odd one out: it does not check a value but inverts the
/// step, which then passes only when it FAILS with that [`ErrorKind`].
///
/// The one-key shape is written and read by hand (see the `Serialize`,
/// `Deserialize` and `JsonSchema` implementations below): serde cannot
/// derive "the only key is the tag", and an untagged enum would answer
/// every mistake with "data did not match any variant".
#[derive(Debug, Clone, PartialEq)]
pub enum Expect {
    /// The value equals this JSON value, compared as an [`MhsValue`].
    Eq(Value),
    /// The value is a number within `tolerance` of `target` (inclusive).
    Near(
        /// `[target, tolerance]`; the tolerance may not be negative.
        (f64, f64),
    ),
    /// The value is a number greater than or equal to this bound.
    Gte(f64),
    /// The value is a number less than or equal to this bound.
    Lte(f64),
    /// The step must fail with this error kind. It passes when it does,
    /// and fails when it succeeds or fails with another kind.
    Error(ErrorKind),
}

/// The classes of [`MhsError`], named the way a scenario file names them.
/// [`Expect::Error`] names one; the report prints the kind of every
/// refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// [`MhsError::Unknown`]: no such device, channel or cell.
    Unknown,
    /// [`MhsError::SafetyViolation`]: the device's envelope refused the
    /// value. Do not retry the same write.
    SafetyViolation,
    /// [`MhsError::GrantRequired`]: the channel is destructive and no
    /// interlock grant is held.
    GrantRequired,
    /// [`MhsError::Aborted`]: the device is latched after an abort; an
    /// operator must clear it.
    Aborted,
    /// [`MhsError::BadValue`]: the value has the wrong shape for the
    /// channel, or is not an MHS value at all.
    BadValue,
    /// [`MhsError::NotMonotonic`]: the clock only advances.
    NotMonotonic,
    /// [`MhsError::Transport`]: the transport failed or does not support
    /// the call — fault injection on real hardware, say.
    Transport,
}

impl ErrorKind {
    /// The class of an MHS error. One kind per [`MhsError`] variant; a
    /// variant added later fails this match at compile time, so the
    /// mapping cannot silently fall behind.
    pub fn of(err: &MhsError) -> Self {
        match err {
            MhsError::Unknown(_) => ErrorKind::Unknown,
            MhsError::SafetyViolation(..) => ErrorKind::SafetyViolation,
            MhsError::GrantRequired(_) => ErrorKind::GrantRequired,
            MhsError::Aborted(_) => ErrorKind::Aborted,
            MhsError::BadValue(_) => ErrorKind::BadValue,
            MhsError::NotMonotonic => ErrorKind::NotMonotonic,
            MhsError::Transport(_) => ErrorKind::Transport,
        }
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            ErrorKind::Unknown => "unknown",
            ErrorKind::SafetyViolation => "safety_violation",
            ErrorKind::GrantRequired => "grant_required",
            ErrorKind::Aborted => "aborted",
            ErrorKind::BadValue => "bad_value",
            ErrorKind::NotMonotonic => "not_monotonic",
            ErrorKind::Transport => "transport",
        };
        f.write_str(name)
    }
}

// `Expect` has no tag of its own: the one key an expectation object carries
// IS its tag. Serde cannot derive that shape, and an `#[serde(untagged)]`
// enum would answer every mistake with "data did not match any variant",
// so the one-key object is parsed by hand and each mistake is named.

impl Serialize for Expect {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            Expect::Eq(expected) => map.serialize_entry("eq", expected)?,
            Expect::Near((target, tolerance)) => {
                map.serialize_entry("near", &[*target, *tolerance])?;
            }
            Expect::Gte(bound) => map.serialize_entry("gte", bound)?,
            Expect::Lte(bound) => map.serialize_entry("lte", bound)?,
            Expect::Error(kind) => map.serialize_entry("error", kind)?,
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Expect {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(ExpectVisitor)
    }
}

/// The five keys an expectation object may carry.
const EXPECT_KEYS: &[&str] = &["eq", "near", "gte", "lte", "error"];

struct ExpectVisitor;

impl<'de> Visitor<'de> for ExpectVisitor {
    type Value = Expect;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "an expectation object with exactly one key: `eq`, `near`, `gte`, `lte` or `error`",
        )
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Expect, A::Error> {
        let mut found: Option<Expect> = None;
        while let Some(key) = map.next_key::<String>()? {
            let value: Value = map.next_value()?;
            let parsed = match key.as_str() {
                "eq" => Expect::Eq(value),
                "near" => Expect::Near(near(&value).map_err(A::Error::custom)?),
                "gte" => Expect::Gte(bound(&value, "gte").map_err(A::Error::custom)?),
                "lte" => Expect::Lte(bound(&value, "lte").map_err(A::Error::custom)?),
                "error" => Expect::Error(error_kind(&value).map_err(A::Error::custom)?),
                other => return Err(A::Error::unknown_field(other, EXPECT_KEYS)),
            };
            if found.replace(parsed).is_some() {
                return Err(A::Error::custom(format!(
                    "an expectation takes exactly one key, found `{key}` as a second one"
                )));
            }
        }
        found.ok_or_else(|| {
            A::Error::custom(
                "an expectation needs exactly one key: `eq`, `near`, `gte`, `lte` or `error`",
            )
        })
    }
}

/// `{"near": [target, tolerance]}`: two numbers, the tolerance not negative.
fn near(value: &Value) -> Result<(f64, f64), String> {
    let pair = value
        .as_array()
        .filter(|pair| pair.len() == 2)
        .ok_or_else(|| format!("`near` takes [target, tolerance], got {value}"))?;
    let target = bound(&pair[0], "near target")?;
    let tolerance = bound(&pair[1], "near tolerance")?;
    if tolerance < 0.0 {
        return Err(format!(
            "`near` tolerance may not be negative, got {tolerance}"
        ));
    }
    Ok((target, tolerance))
}

/// A finite JSON number, or a message naming where it should have been.
fn bound(value: &Value, what: &str) -> Result<f64, String> {
    value
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| format!("`{what}` must be a finite number, got {value}"))
}

/// `{"error": kind}`: the name of an [`ErrorKind`].
fn error_kind(value: &Value) -> Result<ErrorKind, String> {
    serde_json::from_value(value.clone())
        .map_err(|e| format!("`error` must name an error kind (one of unknown, safety_violation, grant_required, aborted, bad_value, not_monotonic, transport): {e}"))
}

impl JsonSchema for Expect {
    fn schema_name() -> String {
        "Expect".to_string()
    }

    fn json_schema(gen: &mut schemars::gen::SchemaGenerator) -> Schema {
        // An object with exactly one of the five keys, each of its own
        // shape — the same contract `ExpectVisitor` enforces.
        let object = ObjectValidation {
            properties: [
                ("eq".to_string(), gen.subschema_for::<Value>()),
                (
                    "near".to_string(),
                    SchemaObject {
                        instance_type: Some(InstanceType::Array.into()),
                        array: Some(Box::new(ArrayValidation {
                            items: Some(number().into()),
                            min_items: Some(2),
                            max_items: Some(2),
                            ..Default::default()
                        })),
                        ..Default::default()
                    }
                    .into(),
                ),
                ("gte".to_string(), number()),
                ("lte".to_string(), number()),
                ("error".to_string(), gen.subschema_for::<ErrorKind>()),
            ]
            .into_iter()
            .collect(),
            additional_properties: Some(Box::new(false.into())),
            min_properties: Some(1),
            max_properties: Some(1),
            ..Default::default()
        };
        SchemaObject {
            instance_type: Some(InstanceType::Object.into()),
            object: Some(Box::new(object)),
            ..Default::default()
        }
        .into()
    }
}

/// A JSON number.
fn number() -> Schema {
    SchemaObject {
        instance_type: Some(InstanceType::Number.into()),
        ..Default::default()
    }
    .into()
}

// ──────────────────────────────────────────────────────────────────────
// Running a scenario
// ──────────────────────────────────────────────────────────────────────

/// What one step did, before its `expect` is applied.
enum Outcome {
    /// The step ran. `value` is the resulting value for `effect` and
    /// `view`, and `None` for a step that has nothing to check.
    Ran {
        /// One line saying what happened.
        detail: String,
        /// The resulting value, when the step has one.
        value: Option<MhsValue>,
    },
    /// The adapter or the transport refused the step.
    Refused(MhsError),
    /// The step ran but a condition on its result did not hold — the only
    /// case is a `program` whose `completed` disagrees with
    /// `expect_completed`.
    Unmet(String),
}

/// The result of one step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StepReport {
    /// The step's position in the scenario, from 0.
    pub index: usize,
    /// The step's `op`, as written in the file (`bind`, `effect`, ...).
    pub op: String,
    /// True when the step ran and met its expectation. False for the
    /// failing step and for every step after it.
    pub passed: bool,
    /// What happened: the step's outcome, why it failed, or
    /// `not run (stopped at step N)`.
    pub detail: String,
}

/// The result of a whole scenario: every step, in order, and whether all
/// of them passed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScenarioReport {
    /// The scenario's `name`.
    pub name: String,
    /// True when every step passed — and the scenario had at least one
    /// step. An empty scenario does not pass: nothing was shown.
    pub passed: bool,
    /// One entry per step of the scenario, in order.
    pub steps: Vec<StepReport>,
}

impl ScenarioReport {
    /// The index of the step that failed the scenario, or `None` when
    /// the scenario passed — or had no steps, which is also a failure
    /// with no step to blame.
    pub fn failed_at(&self) -> Option<usize> {
        if self.steps.is_empty() {
            return None;
        }
        self.steps.iter().position(|s| !s.passed)
    }
}

impl fmt::Display for ScenarioReport {
    /// One line per step (`index`, status, `op`, detail), then the
    /// verdict: `PASS n/n steps`, or `FAIL at step N (op): detail`.
    /// Steps are numbered from 0, matching [`StepReport::index`].
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{}", self.name)?;
        let mut failed = false;
        for step in &self.steps {
            let status = match (step.passed, failed) {
                (true, _) => "PASS",
                (false, false) => {
                    failed = true;
                    "FAIL"
                }
                (false, true) => "NOT RUN",
            };
            writeln!(
                f,
                "  {:<4} {:<8} {:<12} {}",
                step.index, status, step.op, step.detail
            )?;
        }
        match self.failed_at() {
            Some(index) => write!(
                f,
                "FAIL at step {index} ({}): {}",
                self.steps[index].op, self.steps[index].detail
            ),
            None if self.passed => {
                write!(f, "PASS {}/{} steps", self.steps.len(), self.steps.len())
            }
            None => write!(f, "FAIL: the scenario has no steps"),
        }
    }
}

/// Run a scenario against an adapter, step by step, and report every step.
///
/// The first failing step — an error from the adapter or the transport, a
/// refused `disturb`, an unmet `expect`, a `program` whose `completed`
/// disagrees with `expect_completed` — ends the run: it is reported as
/// failed and every later step as `not run`. The adapter is left in the
/// state the failed step left it, which is the honest state to inspect.
pub fn run<C: MhsClient>(adapter: &mut QuiltMhsAdapter<C>, scenario: &Scenario) -> ScenarioReport {
    let mut steps = Vec::with_capacity(scenario.steps.len());
    let mut stopped_at: Option<usize> = None;
    for (index, step) in scenario.steps.iter().enumerate() {
        let op = op_name(step).to_string();
        if let Some(at) = stopped_at {
            steps.push(StepReport {
                index,
                op,
                passed: false,
                detail: format!("not run (stopped at step {at})"),
            });
            continue;
        }
        let (passed, detail) = match judge(run_step(adapter, step), expect_of(step)) {
            Ok(detail) => (true, detail),
            Err(why) => {
                stopped_at = Some(index);
                (false, why)
            }
        };
        steps.push(StepReport {
            index,
            op,
            passed,
            detail,
        });
    }
    ScenarioReport {
        name: scenario.name.clone(),
        passed: stopped_at.is_none() && !scenario.steps.is_empty(),
        steps,
    }
}

/// Load a scenario from a JSON file and run it on the transport it names.
pub fn run_file(path: &Path) -> MhsResult<ScenarioReport> {
    let scenario = load(path)?;
    let mut adapter = adapter_for(scenario.transport)?;
    Ok(run(&mut adapter, &scenario))
}

/// Build a fresh adapter for a transport: a new [`MockMHS`] lab for
/// [`Transport::Mock`], a new demo sheet for [`Transport::QuiltDemo`].
/// Nothing is shared between calls — every run starts from the lab's
/// initial state, which is what makes the examples reproducible.
///
/// Infallible today; it returns a [`MhsResult`] because a transport that
/// has to open a connection before it can be used will be able to fail.
pub fn adapter_for(transport: Transport) -> MhsResult<QuiltMhsAdapter<Box<dyn MhsClient>>> {
    let client: Box<dyn MhsClient> = match transport {
        Transport::Mock => Box::new(MockMHS::new()),
        Transport::QuiltDemo => Box::new(QuiltDeviceProfile::demo("quilt-demo")),
    };
    Ok(QuiltMhsAdapter::new(client))
}

/// Load a scenario from a JSON file. Every way a file can be wrong is an
/// error that names the file and the problem: invalid JSON, a `$type`
/// other than `"Scenario"`, an unknown `op`, an unknown field, an
/// expectation with the wrong shape.
pub fn load(path: &Path) -> MhsResult<Scenario> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| MhsError::Transport(format!("{}: io: {e}", path.display())))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| MhsError::Transport(format!("{}: json: {e}", path.display())))?;
    serde_json::from_value(value)
        .map_err(|e| MhsError::Transport(format!("{}: json: {e}", path.display())))
}

// ──────────────────────────────────────────────────────────────────────
// Step execution
// ──────────────────────────────────────────────────────────────────────

/// The `op` of a step, exactly as it is written in a file.
fn op_name(step: &Step) -> &'static str {
    match step {
        Step::Bind { .. } => "bind",
        Step::BindDevice { .. } => "bind_device",
        Step::Link { .. } => "link",
        Step::Grant { .. } => "grant",
        Step::Effect { .. } => "effect",
        Step::View { .. } => "view",
        Step::Tick { .. } => "tick",
        Step::Program { .. } => "program",
        Step::Disturb { .. } => "disturb",
        Step::Abort { .. } => "abort",
        Step::Forget { .. } => "forget",
    }
}

/// The expectation a step carries, if any.
fn expect_of(step: &Step) -> Option<&Expect> {
    match step {
        Step::Effect { expect, .. } | Step::View { expect, .. } => expect.as_ref(),
        _ => None,
    }
}

/// Run one step. A refusal from the adapter or the transport is kept as
/// the error it was, so an `{"error": kind}` expectation can name it.
fn run_step<C: MhsClient>(adapter: &mut QuiltMhsAdapter<C>, step: &Step) -> Outcome {
    execute(adapter, step).unwrap_or_else(Outcome::Refused)
}

/// Run one step, with every refusal — the adapter's, the transport's, and
/// a value that is not an MHS value — as the [`MhsError`] that caused it.
/// A `disturb` the transport cannot do is rewritten to say so.
fn execute<C: MhsClient>(adapter: &mut QuiltMhsAdapter<C>, step: &Step) -> MhsResult<Outcome> {
    match step {
        Step::Bind { cell, value } => {
            let value = mhs_value(value)?;
            adapter.bind(cell, value.clone())?;
            Ok(ran(format!("{cell} = {}", show(&value)), None))
        }
        Step::BindDevice {
            cell,
            device,
            channel,
            hands,
        } => {
            adapter.bind_to_device(cell, device, channel, hands)?;
            let hands = if hands.is_empty() {
                String::new()
            } else {
                format!(" (hands: {})", hands.join(", "))
            };
            Ok(ran(format!("{cell} → {device}:{channel}{hands}"), None))
        }
        Step::Link { from, to } => {
            adapter.link(from, to)?;
            Ok(ran(format!("{from} → {to}"), None))
        }
        Step::Grant {
            cell,
            device,
            channel,
        } => {
            adapter.grant(cell, device, channel)?;
            Ok(ran(format!("{cell} holds {device}:{channel}"), None))
        }
        Step::Effect { cell, value, .. } => {
            let value = mhs_value(value)?;
            let samples = adapter.effect(cell, value.clone())?;
            // The resulting value is the machine's own answer when a
            // device was written (the last sample of the chain), and the
            // local value otherwise. No transport clamps — a refused write
            // changes nothing — so they agree whenever both exist.
            let landed = samples
                .last()
                .map(|s| s.value.clone())
                .unwrap_or_else(|| value.clone());
            let written: Vec<String> = samples
                .iter()
                .map(|s| format!("{}:{}", s.device, s.channel))
                .collect();
            let detail = if written.is_empty() {
                format!("{cell} = {}", show(&value))
            } else {
                format!("{cell} = {} → {}", show(&value), written.join(", "))
            };
            Ok(ran(detail, Some(landed)))
        }
        Step::View { cell, .. } => {
            let value = adapter.view(cell)?;
            Ok(ran(format!("{cell} = {}", show(&value)), Some(value)))
        }
        Step::Tick { dt } => {
            let t = adapter.tick(*dt)?;
            Ok(ran(format!("dt = {dt} s, clock at {t} s"), None))
        }
        Step::Program {
            steps,
            expect_completed,
        } => {
            let commands: Vec<Command> = steps
                .iter()
                .map(ProgramStep::command)
                .collect::<MhsResult<_>>()?;
            let receipt = adapter.run_program(commands)?;
            let outcome = match (&receipt.completed, &receipt.abort_reason) {
                (true, _) => "completed".to_string(),
                (false, Some(reason)) => format!("aborted: {reason}"),
                (false, None) => "not completed".to_string(),
            };
            let detail = format!(
                "{}/{} steps accepted, {outcome}",
                receipt.accepted_steps,
                steps.len()
            );
            match expect_completed {
                Some(wanted) if *wanted != receipt.completed => Ok(Outcome::Unmet(format!(
                    "expected completed = {wanted}, got completed = {}: {detail}",
                    receipt.completed
                ))),
                _ => Ok(ran(detail, None)),
            }
        }
        Step::Disturb {
            device,
            channel,
            value,
        } => {
            let value = mhs_value(value)?;
            match adapter.client_mut().disturb(device, channel, value) {
                Ok(sample) => Ok(ran(
                    format!(
                        "{device}:{channel} = {} (injected by the world)",
                        show(&sample.value)
                    ),
                    None,
                )),
                Err(MhsError::Transport(e)) => Err(MhsError::Transport(format!(
                    "{e}; this transport cannot inject faults — physics is a simulator affordance (A-15), never a command"
                ))),
                Err(e) => Err(e),
            }
        }
        Step::Abort { device, reason } => {
            let receipt = adapter.client_mut().abort(device, reason)?;
            // First-out: a device that was already latched keeps the
            // reason that stopped it, and the report shows that reason.
            let detail = if receipt.reason == *reason {
                format!("{device} latched: {reason}")
            } else {
                format!("{device} was already latched: {}", receipt.reason)
            };
            Ok(ran(detail, None))
        }
        Step::Forget { cell } => {
            let receipt = adapter.forget(cell)?;
            let mut detail = format!(
                "{cell} forgotten: {} link(s) removed, {} grant(s) released",
                receipt.links_removed, receipt.grants_released
            );
            if !receipt.devices_aborted.is_empty() {
                detail.push_str(&format!(
                    ", device(s) aborted: {}",
                    receipt.devices_aborted.join(", ")
                ));
            }
            Ok(ran(detail, None))
        }
    }
}

/// Apply a step's `expect` to what the step did: the step's detail when
/// it passes, the reason it failed otherwise.
fn judge(outcome: Outcome, expect: Option<&Expect>) -> Result<String, String> {
    match (outcome, expect) {
        (Outcome::Ran { detail, value }, Some(Expect::Error(kind))) => {
            let value = value
                .map(|v| format!(" and produced {v:?}"))
                .unwrap_or_default();
            Err(format!(
                "expected the step to fail with {kind}, but it succeeded{value}: {detail}"
            ))
        }
        (Outcome::Ran { detail, value }, Some(expect)) => match value {
            Some(value) => check(expect, &value).map(|()| detail),
            None => Err(format!(
                "this step produced no value to check against {expect:?}"
            )),
        },
        (Outcome::Ran { detail, value: _ }, None) => Ok(detail),
        (Outcome::Refused(err), Some(Expect::Error(kind))) => {
            let got = ErrorKind::of(&err);
            if got == *kind {
                Ok(format!("refused as expected ({got}): {err}"))
            } else {
                Err(format!(
                    "expected the step to fail with {kind}, but it failed with {got}: {err}"
                ))
            }
        }
        (Outcome::Refused(err), _) => Err(format!("{}: {err}", ErrorKind::of(&err))),
        (Outcome::Unmet(why), Some(Expect::Error(kind))) => Err(format!(
            "expected the step to fail with {kind}, but it succeeded: {why}"
        )),
        (Outcome::Unmet(why), _) => Err(why),
    }
}

/// Check a value against a value expectation (`eq`, `near`, `gte`, `lte`).
/// The message says what was expected and what the step got.
fn check(expect: &Expect, actual: &MhsValue) -> Result<(), String> {
    let unmet = |what: &str, got: String| Err(format!("expected {what}, got {got}"));
    match expect {
        Expect::Eq(expected) => match MhsValue::from_json(expected.clone()) {
            Ok(want) if &want == actual => Ok(()),
            Ok(want) => {
                // Numerically equal but spelled differently (37 vs 37.0):
                // say so, because the JSON alone reads like a bug.
                let note = match (want.as_f64(), actual.as_f64()) {
                    (Some(w), Some(a)) if w == a => {
                        format!(" — the spelling is kept, {want:?} is not {actual:?}")
                    }
                    _ => String::new(),
                };
                unmet(&show(&want), format!("{}{note}", show(actual)))
            }
            Err(e) => Err(format!("the expected value is not an MHS value: {e}")),
        },
        Expect::Near((target, tolerance)) => {
            check_number(actual, &format!("{target} ± {tolerance}"), |n| {
                (n - target).abs() <= *tolerance
            })
        }
        Expect::Gte(bound) => check_number(actual, &format!(">= {bound}"), |n| n >= *bound),
        Expect::Lte(bound) => check_number(actual, &format!("<= {bound}"), |n| n <= *bound),
        Expect::Error(_) => Err(
            "an `error` expectation is checked against the step's failure, not a value".to_string(),
        ),
    }
}

/// A numeric expectation: a non-numeric actual is unmet, never an error.
fn check_number(actual: &MhsValue, what: &str, holds: impl Fn(f64) -> bool) -> Result<(), String> {
    match actual.as_f64() {
        Some(n) if holds(n) => Ok(()),
        Some(n) => Err(format!("expected {what}, got {n}")),
        None => Err(format!(
            "expected {what}, got {} which is not a number",
            show(actual)
        )),
    }
}

/// A step's natural-JSON value as an [`MhsValue`]; a value that is not an
/// MHS value is a `bad_value` refusal.
fn mhs_value(value: &Value) -> MhsResult<MhsValue> {
    MhsValue::from_json(value.clone())
}

/// A step that ran.
fn ran(detail: String, value: Option<MhsValue>) -> Outcome {
    Outcome::Ran { detail, value }
}

/// A value for a detail line: its JSON spelling (`37`, `true`, `"A1"`,
/// `null`).
fn show(value: &MhsValue) -> String {
    value.to_json().to_string()
}
