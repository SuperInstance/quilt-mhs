//! Types for the Model Hardware Standard (MHS) surface, as announced
//! 2026-08-27. Every field here is either (a) named in press coverage
//! (sourced in `MHS-SPEC-WATCH.md`) or (b) a **clearly-marked assumption**
//! (`A-n` in `MHS-SPEC-WATCH.md`). When the real spec lands, these types are
//! the ONLY thing that changes; the ports (`client::MhsClient`,
//! `device::QuiltDeviceProfile`) are stable.
//!
//! Two things in here are ours rather than the spec's, and both exist
//! because a manifest is only a safety envelope if it is internally
//! consistent: [`DeviceManifest::validate`] checks the rules that make an
//! envelope enforceable, and [`MhsValue::from_json`] / [`MhsValue::to_json`]
//! convert between the wire-shaped enum and plain JSON for humans, CLIs
//! and agents.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// A scalar value crossing the MHS boundary. Deliberately tiny: the press
/// surface is "read" (get temperature) / "write" (set temperature) style
/// primitives, so scalars plus null cover the announced shape without
/// inventing container semantics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum MhsValue {
    /// No value: a channel that has never been written, or a local cell
    /// before its first bind. Not a number — every channel kind refuses
    /// a `Null` write.
    Null,
    /// A boolean. Shutter open/closed, scram, enable.
    Bool(bool),
    /// A signed integer. [`MhsValue::from_json`] picks this variant
    /// whenever a JSON number is written without a fraction or exponent
    /// and fits in `i64` (`65` is `Int`; `65.0` is `Float`).
    Int(i64),
    /// A floating-point number. The envelope refuses non-finite floats
    /// (NaN, ±∞) at the write boundary: NaN compares false against every
    /// bound, so it slips past any check phrased as "greater than the
    /// limit", and once it reaches a device clock or a lagging channel it
    /// never leaves.
    Float(f64),
    /// Free text. Sample IDs, log lines, operator notes.
    Str(String),
}

impl MhsValue {
    /// The numeric view of this value: `Int` widened to `f64` (exact up
    /// to 2^53), `Float` as-is, `None` for everything else. This is what
    /// the envelope range-checks. It is `None` for `Null`, so a `Null`
    /// write to a ranged channel is refused by the channel's
    /// [`ChannelKind`] check rather than by its range.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            MhsValue::Int(i) => Some(*i as f64),
            MhsValue::Float(f) => Some(*f),
            _ => None,
        }
    }

    /// Interpret plain JSON as an MHS value — the human-facing inverse of
    /// the externally tagged wire form (`{"Float": 65.0}`), for CLIs,
    /// agents and config files that would rather write `65.0`.
    ///
    /// A number becomes [`MhsValue::Int`] when it is an integer that fits
    /// `i64`, and [`MhsValue::Float`] otherwise; the spelling is kept
    /// (`65` → `Int(65)`, `65.0` → `Float(65.0)`, `65.5` → `Float(65.5)`).
    /// An integer too large for `i64` while still an integer this layer
    /// can see (`i64::MAX` exclusive through `u64::MAX`) is
    /// [`MhsError::BadValue`], not a float: a widened integer is a
    /// different number, and one the envelope would then police under a
    /// shape it never was. Past serde_json's own integer types there is no
    /// spelling left to recover — `18446744073709551616`,
    /// `-9223372036854775809` and `1e20` arrive here already widened, and
    /// are read as floats. Exactness past `i64` is not a promise this crate
    /// can make, so it does not claim one: keep integers inside `i64`.
    /// Strings, booleans and null map one-to-one. Arrays and objects have
    /// no MHS representation and are rejected with
    /// [`MhsError::BadValue`], as is any non-finite number
    /// (`serde_json::Number` cannot hold one, so this guard only fires on
    /// a hand-built value).
    pub fn from_json(v: serde_json::Value) -> MhsResult<MhsValue> {
        match v {
            serde_json::Value::Null => Ok(MhsValue::Null),
            serde_json::Value::Bool(b) => Ok(MhsValue::Bool(b)),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    return Ok(MhsValue::Int(i));
                }
                // An integer that does not fit i64 has no honest
                // representation here: widening it to a Float would send a
                // different number than the one written (18446744073709551615
                // becomes 1.8446744073709552e19), and the envelope would
                // then range-check the substitute. Refuse it by name.
                if n.is_u64() {
                    return Err(MhsError::BadValue(format!(
                        "integer {n} is beyond the i64 this envelope carries"
                    )));
                }
                match n.as_f64() {
                    Some(f) if f.is_finite() => Ok(MhsValue::Float(f)),
                    _ => Err(MhsError::BadValue(format!(
                        "number {n} is not a finite value"
                    ))),
                }
            }
            serde_json::Value::String(s) => Ok(MhsValue::Str(s)),
            serde_json::Value::Array(a) => Err(MhsError::BadValue(format!(
                "arrays are not MHS values ({} elements)",
                a.len()
            ))),
            serde_json::Value::Object(o) => Err(MhsError::BadValue(format!(
                "objects are not MHS values ({} keys)",
                o.len()
            ))),
        }
    }

    /// The inverse of [`MhsValue::from_json`]: this value as plain JSON
    /// (`Int(65)` → `65`, `Str("x")` → `"x"`, `Null` → `null`).
    ///
    /// Infallible by signature, with one documented loss: a non-finite
    /// `Float` has no JSON representation (`serde_json::Number` cannot
    /// hold NaN or ±∞) and becomes `null`. The envelope refuses such
    /// values at the write boundary, so this only arises for a value
    /// constructed by hand and never sent to a device.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            MhsValue::Null => serde_json::Value::Null,
            MhsValue::Bool(b) => serde_json::Value::Bool(*b),
            MhsValue::Int(i) => serde_json::Value::Number((*i).into()),
            MhsValue::Float(f) => serde_json::Number::from_f64(*f)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null),
            MhsValue::Str(s) => serde_json::Value::String(s.clone()),
        }
    }
}

/// A stable device identifier, e.g. `mock-arm-01`.
pub type DeviceId = String;

/// What kind of value a channel accepts. This is the vocabulary the
/// device uses to refuse a value of the wrong shape — a setpoint that
/// accepts `Str("hot")` has no envelope at all. Assumption A-1: the real
/// spec's reference file will carry its own type vocabulary; this is the
/// least-commitment version of it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    /// A number (`Int` or `Float`). May declare a `range` and/or a
    /// channel limit; validation requires at least one of the two on
    /// every writable number channel.
    #[default]
    Number,
    /// A boolean (`Bool`). Shutter open/closed, scram, enable.
    Bool,
    /// Free text (`Str`). Sample IDs, log lines, operator notes.
    Text,
    /// One of a fixed set of values, written as `Int` (index) or `Str`
    /// (name). Objective position, plate-slot selection. May declare a
    /// `range` to bound the index.
    Enum,
}

impl ChannelKind {
    /// The kind of a value: `Int`/`Float` → `Number`, `Bool` → `Bool`,
    /// `Str` → `Text`, `Null` → `Number` (nothing to infer from).
    pub fn of(value: &MhsValue) -> Self {
        match value {
            MhsValue::Bool(_) => ChannelKind::Bool,
            MhsValue::Str(_) => ChannelKind::Text,
            _ => ChannelKind::Number,
        }
    }

    /// Does `value` have the shape this kind accepts? Shape only — the
    /// envelope (range, limit, rate) is checked separately.
    pub fn accepts(&self, value: &MhsValue) -> bool {
        match self {
            ChannelKind::Number => matches!(value, MhsValue::Int(_) | MhsValue::Float(_)),
            ChannelKind::Bool => matches!(value, MhsValue::Bool(_)),
            ChannelKind::Text => matches!(value, MhsValue::Str(_)),
            ChannelKind::Enum => matches!(value, MhsValue::Int(_) | MhsValue::Str(_)),
        }
    }

    /// May a channel of this kind carry a `range` or a channel limit?
    /// Only [`ChannelKind::Number`] and [`ChannelKind::Enum`] may; a
    /// range on a boolean or a text channel is a typo or a misunderstanding,
    /// and would silently never fire.
    pub fn is_ranged(&self) -> bool {
        matches!(self, ChannelKind::Number | ChannelKind::Enum)
    }
}

/// A channel on a device — the addressable read/write surface.
/// Press names read ("get temperature") and write ("set temperature") as the
/// core primitives; a device offers named channels for each.
///
/// `Default` is a `Number` channel with no name — meant only as a base for
/// `Channel { name, .., ..Default::default() }` literals.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    /// Channel name, e.g. `bath.setpoint`, `joint1.target`.
    pub name: String,
    /// Physical unit if numeric, e.g. "degC", "deg", "kg".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Whether the agent may write this channel (readable channels are
    /// listed in the manifest's `readable` set).
    pub writable: bool,
    /// Declared numeric range, if any. The MHS driver "enforces" safety
    /// limits (press, 2026-08-27); we model enforcement per channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<(f64, f64)>,
    /// True if writing this channel is destructive / irreversible.
    /// Destructive channels require an explicit grant (our forking rule:
    /// no destructive ops without explicit grant).
    #[serde(default)]
    pub destructive: bool,
    /// The shape of value this channel accepts. Defaults to
    /// [`ChannelKind::Number`] so manifests written before this field
    /// existed keep their meaning.
    #[serde(default)]
    pub kind: ChannelKind,
    /// The value an abort parks this channel at. It is required for the
    /// kinds with no numeric axis to fall back on (`Bool`, `Text`) and
    /// optional elsewhere, where the bound supplies the floor.
    ///
    /// The safe end of a boolean is the vendor's to know and nobody
    /// else's: parking an enable at `false` is right for a laser and dead
    /// wrong for a scram, which parks ENGAGED. So it is declared, never
    /// guessed — see [`Self::park_as_value`] and
    /// [`ManifestError::UnparkableWritable`].
    ///
    /// A declared park must be a value this channel would accept from a
    /// command: its kind, its declared range, and the limit the envelope
    /// enforces. A park outside the range (`range: [0, 10]`,
    /// `park: 9999.0`) is not a safe end, it is an estop that drives the
    /// mechanism past its own bound, and
    /// [`validate`](DeviceManifest::validate) refuses the manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub park: Option<MhsValue>,
}

/// Safety envelope a device declares and enforces. The announcement says the
/// MHS driver produces a reference file describing "what it can measure,
/// what can be adjusted, and what safety limits will be enforced" — this is
/// our concretization of that sentence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SafetyEnvelope {
    /// Hard per-channel numeric limits; writes outside are rejected by the
    /// device, not by agent politeness.
    pub channel_limits: BTreeMap<String, (f64, f64)>,
    /// Maximum accepted write rate per channel, Hz. Assumption A-2.
    pub max_write_rate_hz: BTreeMap<String, f64>,
    /// Destructive channels may only be written while an interlock grant
    /// is held (explicit, revocable, forgettable).
    pub destructive_requires_grant: bool,
    /// Device supports an abort/estop path. Assumption A-6 (press implies
    /// enforcement and error recovery; exact surface unknown).
    pub abort_supported: bool,
}

/// The "reference file" concept from the announcement: what the device is,
/// what it can measure, what can be adjusted, which limits are enforced,
/// plus the natural-language `tags` the announcement describes (e.g. the
/// weight of a robot arm, stored as text rather than code).
///
/// A manifest is a claim; [`DeviceManifest::validate`] is how you check the
/// claim is internally consistent before trusting it as an envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceManifest {
    /// Stable device identifier, unique on the transport, e.g.
    /// `mock-arm-01`. Every `Command`, `Sample` and `AbortReceipt` names
    /// the device by this string.
    pub device_id: DeviceId,
    /// Vendor model name, e.g. "MockArm S1". Informational.
    pub model: String,
    /// Firmware version string. Informational.
    pub firmware: String,
    /// Natural-language knowledge the announcement says users (or an
    /// interviewing agent) write into the driver. Preserved verbatim.
    pub tags: Vec<String>,
    /// Channels the agent may read. A channel listed here and in
    /// `writable` is a read/write channel (an IO cell, a sensor with a
    /// setpoint); that is the normal shape, not a duplicate.
    pub readable: Vec<Channel>,
    /// Channels the agent may write. The device enforces each channel's
    /// declared `range` and any `safety.channel_limits` entry on write.
    pub writable: Vec<Channel>,
    /// The limits the device will enforce, whatever an agent asks for.
    pub safety: SafetyEnvelope,
    /// Transport identifier for the current session, e.g. "mock", "mcp",
    /// "cli", "code-files". The announcement names MCP, CLI, and code files
    /// as the three control mechanisms.
    pub transport: String,
}

impl Channel {
    /// The floor implied by this channel's declared `range` (assumption
    /// A-9), or `None` when it declares no range. For the whole rule —
    /// including a floor derived from an enforced `channel_limits` entry
    /// alone, and a declared park checked against the envelope — use
    /// [`DeviceManifest::park_of`].
    ///
    /// The rule: **zero when the range contains zero, otherwise the range
    /// floor.** A mechanism with a symmetric range — a joint that travels
    /// ±90°, a stage centred on 0 — rests at zero; commanding it to the
    /// negative limit on an estop is not a park, it is a move. A load whose
    /// range starts away from zero — a heater, a pump, a laser current —
    /// goes to its minimum.
    pub fn park_value(&self) -> Option<f64> {
        let (lo, hi) = self.range?;
        if lo <= 0.0 && 0.0 <= hi {
            Some(0.0)
        } else {
            Some(lo)
        }
    }

    /// [`Self::park_value`] as an [`MhsValue`], in the shape this channel
    /// accepts: an `Int` index for an enum, a `Float` for a number. A
    /// parked value has to be one a command could itself have written —
    /// `Float(0.0)` on an enum channel would sit in the state as if it
    /// were legitimate.
    ///
    /// A channel with no numeric axis has a safe end too, and an estop
    /// that leaves it live is not an estop: a boolean parks `false` (an
    /// enable off, a shutter closed, a pump de-energised), a text channel
    /// parks the empty string. `None` is left for the one case with no
    /// declared floor: a number or enum channel with no range.
    ///
    /// A declared `park` wins, because the safe end of a boolean or a
    /// text channel is the vendor's to declare (a scram parks engaged, an
    /// enable parks off) — **but only if the channel's own range accepts
    /// it**. A park outside the declared range is a vendor lie, and an
    /// estop that stores it has driven the mechanism past the limit the
    /// manifest exists to hold; this helper returns `None` rather than
    /// hand it back, and [`DeviceManifest::park_of`] adds the enforced
    /// limit to the same test. A channel with neither a declared park nor
    /// a numeric axis has no honest park value at all, and
    /// [`DeviceManifest::validate`] refuses the manifest rather than
    /// guessing one.
    pub fn park_as_value(&self) -> Option<MhsValue> {
        if let Some(park) = &self.park {
            let in_range = self
                .range
                .map_or(true, |(lo, hi)| interval_contains(park, lo, hi));
            return if self.kind.accepts(park) && in_range {
                Some(park.clone())
            } else {
                None
            };
        }
        let floor = self.park_value()?;
        match self.kind {
            ChannelKind::Enum => honest_index(floor).map(MhsValue::Int),
            _ => Some(MhsValue::Float(floor)),
        }
    }

    /// Is `value` inside the channel's declared range? `None` when the
    /// channel declares no range. See [`interval_contains`].
    pub fn range_contains(&self, value: &MhsValue) -> Option<bool> {
        let (lo, hi) = self.range?;
        Some(interval_contains(value, lo, hi))
    }
}

/// The Int index a numeric floor implies, or None when it implies
/// none: an enum parks at an exact index, never at a truncated or saturated
/// guess. A fractional floor ([0.5, 3.5]) and a floor past what an i64
/// index can carry ([1e19, 2e19]) both answer None, and the manifest
/// rejects them rather than writing Int(0) or Int(i64::MAX) into the
/// state - a value the channel's own range would refuse a command for.
fn honest_index(value: f64) -> Option<i64> {
    if value.fract() == 0.0 && value > (i64::MIN as f64) && value < (i64::MAX as f64) {
        Some(value as i64)
    } else {
        None
    }
}

/// Is a numeric value inside `[lo, hi]`? Integers are compared exactly
/// (`i128` against the ceil/floor of the bounds), so an `Int` one past a
/// large ceiling is refused even when its `f64` image rounds back onto the
/// ceiling. Non-numeric values are never inside.
pub fn interval_contains(value: &MhsValue, lo: f64, hi: f64) -> bool {
    match value {
        MhsValue::Int(i) => {
            let i = i128::from(*i);
            i >= lo.ceil() as i128 && i <= hi.floor() as i128
        }
        _ => value
            .as_f64()
            .map(|v| (lo..=hi).contains(&v))
            .unwrap_or(false),
    }
}

impl DeviceManifest {
    /// Check that this manifest is a *trustworthy* envelope: that every
    /// limit it declares is well-formed, points at a real channel, and
    /// covers every channel an agent can drive. Run it on every manifest
    /// before binding anything to the device — a manifest that fails is
    /// not a weaker envelope, it is a hazard that looks like one.
    ///
    /// Returns the first violation, checking in this order:
    ///
    /// 1. identity: [`ManifestError::EmptyDeviceId`],
    ///    [`ManifestError::EmptyTransport`];
    /// 2. uniqueness: [`ManifestError::DuplicateChannel`] within `readable`
    ///    or within `writable`;
    /// 3. each declared range: [`ManifestError::UnrangedKind`] then
    ///    [`ManifestError::BadRange`];
    /// 4. the envelope tables: [`ManifestError::BadLimit`] /
    ///    [`ManifestError::BadRateLimit`] (well-formed), then
    ///    [`ManifestError::UnknownLimitChannel`] (names a declared channel)
    ///    and [`ManifestError::UnknownRateLimitChannel`] (names a writable
    ///    channel), then [`ManifestError::UnrangedKind`];
    /// 5. coverage: [`ManifestError::UnenforcedWritable`] for every
    ///    writable channel with a numeric axis (`Number` or `Enum`) that
    ///    has neither a range nor a limit, and
    ///    [`ManifestError::UnparkableWritable`] for every writable channel
    ///    that cannot name a park value its own envelope would accept;
    /// 6. interlock: [`ManifestError::DestructiveUnguarded`];
    /// 7. agreement: [`ManifestError::LimitOutsideRange`].
    ///
    /// Well-formedness is checked before cross-references on purpose: a
    /// malformed limit is reported as such even when it also names an
    /// unknown channel, because the first is the typo that explains the
    /// second.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.device_id.trim().is_empty() {
            return Err(ManifestError::EmptyDeviceId);
        }
        if self.transport.trim().is_empty() {
            return Err(ManifestError::EmptyTransport);
        }

        // The same name in both lists is a read/write channel. Only a
        // repeat WITHIN one list is a duplicate.
        for list in [&self.readable, &self.writable] {
            let mut seen: BTreeSet<&str> = BTreeSet::new();
            for ch in list {
                if ch.name.trim().is_empty() {
                    return Err(ManifestError::EmptyChannelName);
                }
                if !seen.insert(ch.name.as_str()) {
                    return Err(ManifestError::DuplicateChannel(ch.name.clone()));
                }
            }
        }
        // A channel listed as both readable and writable must say the same
        // thing twice: two entries for one name with different ranges,
        // kinds or destructive flags means an agent reading the readable
        // list sees a different envelope than the one the device enforces.
        for w in &self.writable {
            if let Some(r) = self.readable.iter().find(|c| c.name == w.name) {
                if r.range != w.range || r.kind != w.kind || r.destructive != w.destructive {
                    return Err(ManifestError::ReadWriteMismatch {
                        channel: w.name.clone(),
                    });
                }
            }
        }

        for ch in self.readable.iter().chain(self.writable.iter()) {
            if let Some(range) = ch.range {
                if !ch.kind.is_ranged() {
                    return Err(ManifestError::UnrangedKind {
                        channel: ch.name.clone(),
                        kind: ch.kind,
                    });
                }
                if !sane_interval(range) {
                    return Err(ManifestError::BadRange {
                        channel: ch.name.clone(),
                        range,
                    });
                }
            }
        }

        for (channel, limit) in &self.safety.channel_limits {
            if !sane_interval(*limit) {
                return Err(ManifestError::BadLimit {
                    channel: channel.clone(),
                    limit: *limit,
                });
            }
            let ch = self
                .declared_channel(channel)
                .ok_or_else(|| ManifestError::UnknownLimitChannel(channel.clone()))?;
            if !ch.kind.is_ranged() {
                return Err(ManifestError::UnrangedKind {
                    channel: channel.clone(),
                    kind: ch.kind,
                });
            }
        }

        for (channel, hz) in &self.safety.max_write_rate_hz {
            if !(hz.is_finite() && *hz >= 0.0) {
                return Err(ManifestError::BadRateLimit {
                    channel: channel.clone(),
                    hz: *hz,
                });
            }
            if self.writable_channel(channel).is_none() {
                return Err(ManifestError::UnknownRateLimitChannel(channel.clone()));
            }
        }

        // A numeric axis is the one thing an agent can push without asking:
        // a number has no other bound, and an enum index is the same axis
        // spelled as a position.
        for ch in &self.writable {
            if ch.kind.is_ranged()
                && ch.range.is_none()
                && !self.safety.channel_limits.contains_key(&ch.name)
            {
                return Err(ManifestError::UnenforcedWritable {
                    channel: ch.name.clone(),
                });
            }
        }

        // Every writable channel must name a value an estop can leave it
        // at, and that value must be one this envelope itself would accept
        // for a command write: same kind, inside the declared range, inside
        // the enforced limit, an exact index for an enum.
        //
        // This is the parking consequence of the bounds rule above: a
        // channel held only by channel_limits has a real floor and must
        // park there, a declared park outside the range is a vendor lie, and
        // a boolean has no honest park until someone who knows the machine
        // says which end is safe (a scram parks engaged, an enable parks
        // off). A writable with no honest park is refused rather than left
        // live by the stop.
        for ch in &self.writable {
            if self.park_of(ch).is_none() {
                return Err(ManifestError::UnparkableWritable {
                    channel: ch.name.clone(),
                    kind: ch.kind,
                });
            }
        }

        if !self.safety.destructive_requires_grant {
            if let Some(ch) = self
                .readable
                .iter()
                .chain(self.writable.iter())
                .find(|c| c.destructive)
            {
                return Err(ManifestError::DestructiveUnguarded {
                    channel: ch.name.clone(),
                });
            }
        }

        for (channel, limit) in &self.safety.channel_limits {
            if let Some(range) = self.declared_channel(channel).and_then(|c| c.range) {
                if limit.0 < range.0 || limit.1 > range.1 {
                    return Err(ManifestError::LimitOutsideRange {
                        channel: channel.clone(),
                    });
                }
            }
        }

        Ok(())
    }

    /// Can an abort park this channel? Either it declares a park value the
    /// channel itself accepts, or its kind has a numeric axis whose range
    /// supplies one ([`Channel::park_value`]).
    /// The interval that bounds this channel's numeric axis: its declared
    /// range, or the limit the envelope enforces on it. Either is a real
    /// bound — a channel held to 0..100 by `channel_limits` has a floor an
    /// estop can put it at, exactly like one with a `range`.
    fn bounds(&self, ch: &Channel) -> Option<(f64, f64)> {
        ch.range
            .or_else(|| self.safety.channel_limits.get(&ch.name).copied())
    }

    /// Does this envelope accept `value` for `ch`? The same gate a command
    /// write passes: the channel's kind, its declared range, and the limit
    /// the envelope enforces. An enum's *name* spelling is outside this
    /// gate (A-11); an enum's park has to be an honest index either way.
    pub fn envelope_allows(&self, ch: &Channel, value: &MhsValue) -> bool {
        if !ch.kind.accepts(value) {
            return false;
        }
        if ch.kind == ChannelKind::Enum && !matches!(value, MhsValue::Int(_)) {
            return false;
        }
        if ch
            .range
            .is_some_and(|(lo, hi)| !interval_contains(value, lo, hi))
        {
            return false;
        }
        !self
            .safety
            .channel_limits
            .get(&ch.name)
            .is_some_and(|&(lo, hi)| !interval_contains(value, lo, hi))
    }

    /// The value an abort leaves `ch` at, checked against the envelope this
    /// manifest enforces — or `None` when the manifest gives no honest one.
    ///
    /// `Some` is a promise with teeth: the value is one a command write
    /// could have put there. Same kind, inside the declared range, inside
    /// the enforced limit, and for an enum an exact `i64` index. The
    /// candidate is the channel's declared `park` when it has one, else the
    /// floor of whichever bound it has (its range, or the limit alone).
    ///
    /// This is what makes an estop an estop rather than a latch: a writable
    /// channel that cannot name such a value is refused by
    /// [`validate`](Self::validate), so nothing gets served that the stop
    /// would leave live.
    pub fn park_of(&self, ch: &Channel) -> Option<MhsValue> {
        if let Some(declared) = &ch.park {
            return self.envelope_allows(ch, declared).then(|| declared.clone());
        }
        let (lo, hi) = self.bounds(ch)?;
        let floor = if lo <= 0.0 && 0.0 <= hi { 0.0 } else { lo };
        match ch.kind {
            ChannelKind::Enum => honest_index(floor).map(MhsValue::Int),
            _ => Some(MhsValue::Float(floor)),
        }
    }

    /// The writable channel named `name`, if the manifest has one. Write
    /// rates are indexed by writable channels only — a rate on a channel
    /// nobody can write is meaningless.
    fn writable_channel(&self, name: &str) -> Option<&Channel> {
        self.writable.iter().find(|c| c.name == name)
    }

    /// The channel named `name` in either list, preferring the writable
    /// entry when a read/write channel is listed twice. Limits are indexed
    /// this way: a limit on a readable-only channel is inert, not unsafe.
    fn declared_channel(&self, name: &str) -> Option<&Channel> {
        self.writable_channel(name)
            .or_else(|| self.readable.iter().find(|c| c.name == name))
    }
}

/// `[lo, hi]` with both bounds finite and `lo <= hi`. A non-finite bound
/// or an inverted interval never contains what its author meant.
fn sane_interval((lo, hi): (f64, f64)) -> bool {
    lo.is_finite() && hi.is_finite() && lo <= hi
}

/// Why a [`DeviceManifest`] cannot be trusted as an envelope — the
/// violation reported by [`DeviceManifest::validate`].
///
/// `#[non_exhaustive]`: validation rules are safety rules and will grow
/// (the file loader and the wire server add their own). Match with a `_` arm.
///
/// `PartialEq` but not `Eq`: several payloads carry the offending `f64`,
/// and a non-finite value — exactly what [`ManifestError::BadRange`] and
/// friends exist to report — is not equal to itself. (The compiler enforces
/// this: `derive(Eq)` is rejected on an `f64` payload.)
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum ManifestError {
    /// `device_id` is empty (or whitespace). Commands, samples and abort
    /// receipts all name the device by this string; an empty one cannot
    /// be routed, and two devices with an empty id are indistinguishable
    /// to every grant and abort check.
    EmptyDeviceId,
    /// `transport` is empty (or whitespace). The transport id is how an
    /// audit trail says *how* a command reached a device; an empty one
    /// makes the provenance of every write unanswerable.
    EmptyTransport,
    /// The channel is listed twice in `readable` or twice in `writable`.
    /// Two entries for one name can carry two different ranges, two
    /// different `destructive` flags — and the enforcement code only ever
    /// looks at the first.
    DuplicateChannel(String),
    /// A channel has an empty (or whitespace) name. It can never be
    /// addressed unambiguously, and a limit keyed by `""` protects
    /// nothing while looking like a declaration.
    EmptyChannelName,
    /// The channel is listed in both `readable` and `writable`, but the two
    /// entries disagree on `range`, `kind` or `destructive`. An agent reads
    /// the readable list and sees one envelope; the device enforces the
    /// other.
    ReadWriteMismatch {
        /// The channel whose two entries disagree.
        channel: String,
    },
    /// The channel declares `range = [lo, hi]` with `lo > hi` or a
    /// non-finite bound. The declaration reads like a limit but is not
    /// one: an inverted interval contains nothing (every write is
    /// refused — the channel is dead and the manifest does not say so),
    /// and a NaN bound compares false against every value, so whether
    /// writes pass depends on how the check happens to be phrased.
    BadRange {
        /// The channel carrying the malformed range.
        channel: String,
        /// The offending `[lo, hi]`.
        range: (f64, f64),
    },
    /// `channel_limits` declares `[lo, hi]` for the channel with
    /// `lo > hi` or a non-finite bound — the same defect as
    /// [`ManifestError::BadRange`], on the limit the device *enforces*
    /// rather than the one it merely declares. An inverted interval locks
    /// the channel; a NaN bound makes enforcement depend on how the check
    /// is phrased.
    BadLimit {
        /// The channel the limit applies to.
        channel: String,
        /// The offending `[lo, hi]`.
        limit: (f64, f64),
    },
    /// `max_write_rate_hz` for the channel is negative or non-finite. A
    /// rate limit is what keeps an agent from hammering a mechanism faster
    /// than it can move; a NaN limit disables that check silently
    /// (`NaN > 0.0` is false). Zero is allowed and means "unlimited".
    BadRateLimit {
        /// The channel the rate applies to.
        channel: String,
        /// The offending rate, in Hz.
        hz: f64,
    },
    /// `channel_limits` names a channel the manifest does not declare in
    /// either list. A limit keyed by a misspelled name silently protects
    /// nothing *while looking like it protects the channel whose name was
    /// intended*.
    ///
    /// A limit on a readable-only channel is accepted, unlike a write
    /// rate ([`ManifestError::UnknownRateLimitChannel`]): it never fires
    /// (nothing can write the channel, and every writable number channel
    /// is bounded by [`ManifestError::UnenforcedWritable`] regardless), and
    /// it carries real information — the sensor's valid reading range.
    UnknownLimitChannel(String),
    /// `max_write_rate_hz` names a channel that is not writable. A write
    /// rate on a channel nobody can write is meaningless, and a rate keyed
    /// by a misspelled name looks declared and never fires.
    UnknownRateLimitChannel(String),
    /// A range or a channel limit is declared on a channel of a kind that
    /// cannot be ranged (`Bool` or `Text`). The numeric check would never
    /// fire on a boolean or a string, so the declaration is either a typo
    /// or a misunderstanding of the channel — and it misleads every reader
    /// of the manifest into thinking the channel is bounded.
    UnrangedKind {
        /// The channel carrying the range or limit.
        channel: String,
        /// The channel's kind, which cannot be ranged.
        kind: ChannelKind,
    },
    /// A writable channel has no park value its own envelope would accept,
    /// so an abort has nowhere safe to leave it. Three ways to get here:
    /// declare nothing (a `Bool`/`Text` writable whose safe end nobody
    /// stated — parking an enable at `false` stops a laser and un-trips a
    /// scram, and the second one is the accident); declare a park the
    /// channel would refuse a command for (`range: [0, 10]` with
    /// `park: 9999.0`, or a park outside the enforced limit); or declare an
    /// enum whose floor is not an exact index (`[0.5, 3.5]`, or
    /// `[1e19, 2e19]` — truncating or saturating it parks the channel
    /// outside its own range). Declare a value the channel accepts inside
    /// its bounds, or bound the channel so it has a floor.
    UnparkableWritable {
        /// The writable channel no abort could park.
        channel: String,
        /// The channel's kind, which has no numeric axis to fall back on.
        kind: ChannelKind,
    },
    /// A writable channel with a numeric axis (`Number`, or the index of
    /// an `Enum`) has neither a `range` nor a `channel_limits` entry.
    /// This is the one omission that is unsafe by default: every other
    /// gap in a manifest narrows what an agent may do, but an unbounded
    /// setpoint — or an objective position with no travel declared —
    /// accepts any number an agent sends, and an enum index is a number
    /// the mechanism drives to. Readable channels may be unenforced
    /// (nothing writes them), and `Bool`/`Text` writables have no numeric
    /// axis to bound: they park instead ([`Channel::park_as_value`]).
    UnenforcedWritable {
        /// The writable numeric-axis channel with no bound.
        channel: String,
    },
    /// A channel is marked destructive while `destructive_requires_grant`
    /// is false. The destructive flag is a declaration that a write is
    /// irreversible; without the grant requirement nothing enforces it,
    /// and the manifest advertises a hazard it does not guard.
    DestructiveUnguarded {
        /// The destructive channel that is not grant-gated.
        channel: String,
    },
    /// The channel declares both a `range` and a `channel_limits` entry,
    /// and the limit is not inside the range. Both are "enforced", so one
    /// of them is a typo — and the device will enforce whichever is
    /// narrower, which is not necessarily the one the vendor meant.
    LimitOutsideRange {
        /// The channel whose range and limit disagree.
        channel: String,
    },
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManifestError::EmptyDeviceId => write!(f, "device_id is empty"),
            ManifestError::EmptyTransport => write!(f, "transport is empty"),
            ManifestError::DuplicateChannel(c) => write!(f, "channel '{c}' is listed twice"),
            ManifestError::EmptyChannelName => write!(f, "a channel has an empty name"),
            ManifestError::ReadWriteMismatch { channel } => {
                write!(f, "channel '{channel}' is listed as readable and writable with disagreeing entries")
            }
            ManifestError::BadRange { channel, range } => {
                write!(f, "channel '{channel}' has malformed range {range:?}")
            }
            ManifestError::BadLimit { channel, limit } => {
                write!(f, "channel '{channel}' has malformed limit {limit:?}")
            }
            ManifestError::BadRateLimit { channel, hz } => {
                write!(f, "channel '{channel}' has malformed write rate {hz} Hz")
            }
            ManifestError::UnknownLimitChannel(c) => write!(
                f,
                "channel_limits names '{c}', which no declared channel has"
            ),
            ManifestError::UnknownRateLimitChannel(c) => {
                write!(
                    f,
                    "max_write_rate_hz names '{c}', which is not a writable channel"
                )
            }
            ManifestError::UnrangedKind { channel, kind } => {
                write!(f, "channel '{channel}' is {kind:?} and cannot be ranged")
            }
            ManifestError::UnparkableWritable { channel, kind } => write!(
                f,
                "writable {kind:?} channel '{channel}' has no park value its own envelope accepts (declare a park inside its range and limit, or bound the channel)"
            ),
            ManifestError::UnenforcedWritable { channel } => write!(
                f,
                "writable channel '{channel}' has a numeric axis but neither a range nor a channel limit"
            ),
            ManifestError::DestructiveUnguarded { channel } => write!(
                f,
                "destructive channel '{channel}' exists but destructive_requires_grant is false"
            ),
            ManifestError::LimitOutsideRange { channel } => write!(
                f,
                "channel '{channel}' declares a channel limit outside its range"
            ),
        }
    }
}

impl std::error::Error for ManifestError {}

/// One telemetry sample: a channel value with the device's clock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Sample {
    /// The device the sample came from (its `device_id`).
    pub device: DeviceId,
    /// The channel that was read or written.
    pub channel: String,
    /// The channel's value after the read or write.
    pub value: MhsValue,
    /// Device-local monotonic time (seconds). TICK_monotonicity holds here:
    /// the device clock only advances.
    pub t: f64,
}

/// A single write step, used both for direct writes and for chained
/// programs ("code files" in the announcement: deterministic sequences the
/// device runs without the agent reasoning at every step).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Command {
    /// Target device (its `device_id`).
    pub device: DeviceId,
    /// Target channel; must be in the device's `writable` list.
    pub channel: String,
    /// The value to write; the device enforces its envelope on it.
    pub value: MhsValue,
}

/// Receipt for a chained program ("code file"). All steps run or the
/// device aborts — partial application is reported, never hidden.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ProgramReceipt {
    /// How many steps the device accepted before it stopped. Zero for a
    /// program that failed on its first step; equal to the step count
    /// when `completed` is true.
    pub accepted_steps: usize,
    /// True when every step was accepted. False means the device aborted
    /// at step `accepted_steps` (and, on transports that latch, is now
    /// refusing writes until an operator clears it).
    pub completed: bool,
    /// Why the program stopped, when `completed` is false; `None` on
    /// success. The text is the rejected write's error message.
    pub abort_reason: Option<String>,
}

/// Receipt for an abort/teardown. Assumption A-6: exact MHS abort shape
/// unknown; we record the reason and the device's post-abort state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AbortReceipt {
    /// The device that was aborted (its `device_id`).
    pub device: DeviceId,
    /// The caller's reason, recorded verbatim (e.g. "last interlock
    /// forgotten", "program step rejected").
    pub reason: String,
    /// True when writes are refused until an operator clears the abort.
    pub latched: bool,
}

/// The verdict of a dry-run write ([`MhsClient::preflight`](crate::mhs::client::MhsClient::preflight)): what the
/// device would say about `value` on `channel`, decided without touching
/// the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PreflightReport {
    /// True when nothing in the envelope refuses the value. A destructive
    /// channel can be `accepted` and still `requires_grant`.
    pub accepted: bool,
    /// Every reason the envelope refuses the value, in the order the
    /// device checks them (kind, range, limit, rate). Empty when accepted.
    pub violations: Vec<String>,
    /// True when the channel is destructive and the device requires an
    /// interlock grant for it. Preflight cannot know whether a grant is
    /// held on transports that only publish a manifest, so this is a
    /// requirement, not a verdict.
    pub requires_grant: bool,
}

/// Errors crossing the MHS boundary. Safety violations are first-class:
/// a rejected write never changes device state.
///
/// `#[non_exhaustive]`: the real MHS spec will add kinds — timeouts,
/// authentication, protocol errors — and a downstream `match` must keep a
/// catch-all arm so those route somewhere instead of failing to compile
/// on the day they land. The canonical pattern uses
/// [`MhsError::is_safety`] for the classes an agent must not retry, and
/// binds everything else:
///
/// ```
/// use quilt_mhs::mhs::types::{MhsError, MhsValue};
/// use quilt_mhs::{MhsClient, MockMHS};
///
/// let mut client = MockMHS::new();
/// let arm = "mock-arm-01".to_string();
/// for degrees in [45.0, 250.0] {
///     match client.write(&arm, "joint1.target", MhsValue::Float(degrees)) {
///         Ok(sample) => assert_eq!(sample.value, MhsValue::Float(degrees)),
///         Err(e) if e.is_safety() => {
///             // SafetyViolation | GrantRequired | Aborted: the envelope or the
///             // interlock said no. Sending the same write again cannot
///             // succeed; change what you are asking for.
///             assert!(matches!(e, MhsError::SafetyViolation(..)), "{e}");
///         }
///         Err(MhsError::Unknown(what)) => panic!("wrong device or channel: {what}"),
///         Err(e) => {
///             // BadValue, NotMonotonic, Transport, and every kind a later
///             // release adds. Transient transport faults live here.
///             panic!("transport or caller fault: {e}");
///         }
///     }
/// }
/// ```
///
/// Construction is unaffected: every variant below can still be built
/// by its exact name.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MhsError {
    /// Device or channel does not exist.
    Unknown(String),
    /// Write rejected by the device's safety envelope. Device state is
    /// unchanged. The second element is the human-readable limit that fired.
    SafetyViolation(String, String),
    /// Channel is destructive and no interlock grant is held.
    GrantRequired(String),
    /// Device is latched after an abort; refuses writes until cleared by
    /// an operator.
    Aborted(String),
    /// Malformed value for the channel.
    BadValue(String),
    /// Clock may only advance.
    NotMonotonic,
    /// Transport-level failure (reserved for real transports).
    Transport(String),
}

impl MhsError {
    /// The three classes an agent must NOT retry: the device's envelope
    /// refused the value ([`MhsError::SafetyViolation`]), the channel is
    /// destructive and ungranted ([`MhsError::GrantRequired`]), or the
    /// device is latched after an abort ([`MhsError::Aborted`]). In each
    /// case the same write sent again is refused again — the recovery is
    /// a different value, a grant, or an operator, never a re-send.
    ///
    /// Everything else is a caller or transport fault: `Transport` may be
    /// transient, and `Unknown`, `BadValue` and `NotMonotonic` are fixed
    /// by changing the call, not by repeating it. Which of those applies is
    /// the caller's decision, which is why they are not classified here.
    pub fn is_safety(&self) -> bool {
        matches!(
            self,
            MhsError::SafetyViolation(..) | MhsError::GrantRequired(_) | MhsError::Aborted(_)
        )
    }
}

impl std::fmt::Display for MhsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MhsError::Unknown(s) => write!(f, "unknown device or channel: {s}"),
            MhsError::SafetyViolation(dev, why) => write!(f, "safety violation on {dev}: {why}"),
            MhsError::GrantRequired(s) => write!(f, "interlock grant required: {s}"),
            MhsError::Aborted(s) => write!(f, "device latched after abort: {s}"),
            MhsError::BadValue(s) => write!(f, "bad value: {s}"),
            MhsError::NotMonotonic => write!(f, "clock only advances"),
            MhsError::Transport(s) => write!(f, "transport failure: {s}"),
        }
    }
}

impl std::error::Error for MhsError {}

// Wire transports frame messages as JSON over a byte stream and
// will use `?` on both of these. The `json:` / `io:` prefix keeps the
// failure's origin visible in the message, since `Transport` collapses
// every transport fault into one variant.
impl From<serde_json::Error> for MhsError {
    fn from(e: serde_json::Error) -> Self {
        MhsError::Transport(format!("json: {e}"))
    }
}

impl From<std::io::Error> for MhsError {
    fn from(e: std::io::Error) -> Self {
        MhsError::Transport(format!("io: {e}"))
    }
}

/// Result of any call across the MHS boundary; the error is always
/// [`MhsError`].
pub type MhsResult<T> = Result<T, MhsError>;
