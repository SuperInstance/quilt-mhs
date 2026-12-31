//! Devices defined in JSON: a device vendor ports an instrument by
//! writing a manifest and an initial state, not Rust. (Round 2.)
//!
//! A vendor will happily write JSON; few will write Rust. This module is
//! how an instrument reaches the lab without a line of it. A
//! [`DeviceSpec`] is one JSON object holding exactly what the simulator
//! needs: the manifest (the reference file of A-1 — identity,
//! readable/writable channels, natural-language tags and a safety
//! envelope), an optional initial value per channel in natural JSON, and
//! optional first-order links between channels. [`parse_device`] turns it
//! into a [`SimDevice`]; [`load_lab`] turns a set of files into a
//! [`Lab`] that the whole crate — adapter, conformance suite, scenarios —
//! can drive exactly as it drives the mock.
//!
//! # Nothing is served before the manifest is validated
//!
//! [`parse_device`] runs [`DeviceManifest::validate`] before the device
//! exists (A-14: a manifest whose writable number channels lack a range or
//! limit, whose ranges are inverted, or whose destructive channels do not
//! require grants is invalid and must not be served). An invalid manifest
//! is refused with [`MhsError::Transport`] (`invalid manifest: …`), and
//! the initial state is held to the rule a command obeys: every key must
//! name a declared channel and every value must be finite and of the
//! channel's kind, else [`MhsError::BadValue`].
//!
//! # Shape
//!
//! ```json
//! {
//!   "manifest": {
//!     "device_id": "…", "model": "…", "firmware": "…", "tags": ["…"],
//!     "readable": [ … ], "writable": [ … ],
//!     "safety": { "channel_limits": { … }, "max_write_rate_hz": { … },
//!                 "destructive_requires_grant": true, "abort_supported": true },
//!     "transport": "…"
//!   },
//!   "state": { "bath.setpoint": 22.0 },
//!   "lag": [ { "actual": "bath.temperature", "source": "bath.setpoint", "tau_s": 20.0 } ]
//! }
//! ```
//!
//! `state` and `lag` may be omitted. A channel left out of `state` reads
//! `null` — except a ranged writable, which starts parked at its park
//! value. A channel literal needs `kind` only when it is not `number`.
//! An unknown field in the spec or in a lag pair is refused
//! (`deny_unknown_fields`), so a misspelled `state`, `lag`, `actual`,
//! `source` or `tau_s` is an error rather than a setting silently ignored;
//! inside `manifest` the manifest types' own rules apply.
//! `examples/devices/thermal-bath.json` and `examples/devices/laser.json`
//! are the crate's own mock bath and laser, written this way; a vendor
//! starts from one of them.
//!
//! # Errors
//!
//! Every error names the field, the channel or the file at fault. JSON
//! that does not parse, or a shape the loader does not recognise (an
//! unknown field, a missing `manifest`, a number where an object was
//! expected), arrives as [`MhsError::Transport`] with serde's own message,
//! prefixed `json:`. A file that cannot be read is [`MhsError::Transport`]
//! with its path and the `io:` error. Errors found while building the
//! device keep their kind — `Transport` for an invalid manifest,
//! [`MhsError::BadValue`] for a bad state key, a value of the wrong kind,
//! or a lag pair that names no channel or has a non-positive time constant
//! — and, when they come from a file, carry its path in front.

use crate::mhs::sim::{Lab, SimDevice};
use crate::mhs::types::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One device as a vendor writes it: the manifest, the initial state of
/// its channels and the first-order links between them. Deserialized from
/// one JSON object; unknown fields are refused so that a misspelling
/// fails loudly instead of leaving a channel, a state entry or a lag pair
/// silently unset.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceSpec {
    /// The reference file (A-1): what the device is, what it can measure,
    /// what can be adjusted and which limits it enforces. Validated with
    /// [`DeviceManifest::validate`] before anything is served (A-14).
    pub manifest: DeviceManifest,
    /// channel -> initial value, natural JSON (via [`MhsValue::from_json`]).
    /// Every key must name a channel the manifest declares, and every
    /// value must be finite and of the channel's kind. A ranged writable
    /// left out starts parked at its park value; any other channel left
    /// out reads `Null`.
    #[serde(default)]
    pub state: BTreeMap<String, serde_json::Value>,
    /// First-order links: on every tick, each [`LagSpec::actual`] relaxes
    /// toward its [`LagSpec::source`] with time constant
    /// [`LagSpec::tau_s`].
    #[serde(default)]
    pub lag: Vec<LagSpec>,
}

impl DeviceSpec {
    /// Build the simulated device this spec describes: the manifest is
    /// validated, the state is checked against it and parked where it is
    /// silent, and the lag pairs are checked. This is the step
    /// [`parse_device`] runs after deserializing; it is public so that a
    /// spec built in Rust rather than read from JSON goes through exactly
    /// the same checks.
    pub fn build(self) -> MhsResult<SimDevice> {
        let mut state = BTreeMap::new();
        for (channel, value) in self.state {
            let value = MhsValue::from_json(value)
                .map_err(|e| MhsError::BadValue(format!("state key '{channel}': {e}")))?;
            state.insert(channel, value);
        }
        let mut device = SimDevice::new(self.manifest, state)?;
        for lag in self.lag {
            device = device.with_lag(&lag.actual, &lag.source, lag.tau_s)?;
        }
        Ok(device)
    }
}

/// One first-order link: `actual` relaxes toward `source` with time
/// constant `tau_s` on every tick of the lab.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LagSpec {
    /// The channel that lags — the physical quantity (a temperature, a
    /// stage position, a piezo voltage). Must be a declared number channel.
    pub actual: String,
    /// The channel it relaxes toward — the setpoint or target. Must be a
    /// declared number channel.
    pub source: String,
    /// The time constant, in seconds: after `tau_s` seconds the channel has
    /// covered about 63 % of the gap to its source. Must be a finite
    /// positive number.
    pub tau_s: f64,
}

/// Parse a device from its JSON text ([`DeviceSpec`] for the shape) and
/// build the [`SimDevice`] it describes. See the module doc for the
/// checks and the errors; nothing is served before the manifest
/// validates.
pub fn parse_device(json: &str) -> MhsResult<SimDevice> {
    let spec: DeviceSpec = serde_json::from_str(json)?;
    spec.build()
}

/// [`parse_device`] on the contents of `path`. A file that cannot be read
/// is [`MhsError::Transport`] (`{path}: io: …`); every other error carries
/// the path in front of its message.
pub fn load_device(path: &Path) -> MhsResult<SimDevice> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| MhsError::Transport(format!("{}: io: {e}", path.display())))?;
    parse_device(&text).map_err(|e| at(path, e))
}

/// A lab hosting the device each file describes, at `t = 0` with an empty
/// journal. Each file is loaded with [`load_device`]; discovery then lists
/// the devices in id order, as on every [`Lab`]. Two files describing the
/// same `device_id` are refused with [`MhsError::BadValue`] naming the
/// second file, and no lab is returned. An empty list is an empty lab
/// ([`Lab::empty`]).
pub fn load_lab(paths: &[PathBuf]) -> MhsResult<Lab> {
    let mut lab = Lab::empty();
    for path in paths {
        let device = load_device(path)?;
        lab.add_device(device).map_err(|e| at(path, e))?;
    }
    Ok(lab)
}

/// Put `path` in front of an error's message, keeping its kind, so that a
/// lab loaded from many files says which one is at fault.
fn at(path: &Path, e: MhsError) -> MhsError {
    match e {
        MhsError::Transport(s) => MhsError::Transport(format!("{}: {s}", path.display())),
        MhsError::BadValue(s) => MhsError::BadValue(format!("{}: {s}", path.display())),
        other => other,
    }
}
