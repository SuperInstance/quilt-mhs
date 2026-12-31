//! The simulator: a reusable, envelope-enforcing simulated device
//! ([`SimDevice`]) and the in-memory bus that hosts a set of them
//! ([`Lab`]). (Round 2.)
//!
//! Everything here runs TODAY: no hardware, no real SDK, no network. The
//! pre-built mock lab ([`crate::mhs::mock::MockMHS`]) is one configuration
//! of this machinery — six devices assembled from Rust constructors — and
//! a device vendor's JSON file is another
//! ([`crate::mhs::file::load_device`]). A test builds its own in a few
//! lines with [`SimDevice::new`] and [`SimDevice::with_lag`], and the
//! conformance suite (`crate::mhs::conformance`) runs against any [`Lab`]
//! exactly as it runs against the mock.
//!
//! # A simulated device
//!
//! A [`SimDevice`] *enforces* its declared envelope (violations reject and
//! leave state untouched), latches after abort, parks every writable
//! channel when it does, and steps first-order dynamics on demand. It is built
//! through [`SimDevice::new`], which validates the manifest before
//! anything is served and refuses state the manifest does not describe: a
//! device that exists is one whose envelope can be trusted.
//!
//! The device has no clock, grants or journal of its own. Time is passed
//! in ([`SimDevice::enforce`] takes `now`, [`SimDevice::step`] a `dt`),
//! which is how every device on a [`Lab`] shares one time base. Grants and
//! the journal live on the lab: they are properties of the transport an
//! agent talks to, not of one instrument.
//!
//! # The lab
//!
//! A [`Lab`] is a complete in-memory [`MhsClient`]: devices, grants, one
//! clock and an append-only journal. It keeps TICK_monotonicity and
//! VIEW_purity observable from outside, latches after abort, and steps its
//! own control loop via [`Lab::tick`] — the machine side of quilt's TICK.
//!
//! Two things are deliberately NOT on the [`MhsClient`] trait, because an
//! agent must never do them: [`Lab::clear_abort`] (an agent does not
//! unlatch its own abort) and [`Lab::disturb`] (physics does not ask the
//! envelope for permission). They exist so operators and scenarios can
//! put the lab into states an honest transport would never command.

use crate::mhs::client::MhsClient;
use crate::mhs::types::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One journaled device event; append-only. The journal is the lab's
/// flight recorder: everything that changed a device, or could have, is
/// in here in order — which is what lets a test tell "the read was pure"
/// from "the read happened to return the same value".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum JournalEntry {
    /// A command the envelope accepted and the device applied, at device
    /// time `t`.
    Write {
        /// The device the command was for.
        device: DeviceId,
        /// The channel written.
        channel: String,
        /// The value the device stored.
        value: MhsValue,
        /// Device time of the write.
        t: f64,
    },
    /// A telemetry read at device time `t`. Reads never change state; they
    /// are journaled only so VIEW_purity can be checked from outside (a
    /// read must add exactly one `Read` and nothing else).
    Read {
        /// The device read.
        device: DeviceId,
        /// The channel read.
        channel: String,
        /// Device time of the read.
        t: f64,
    },
    /// The device latched. `reason` is what the caller passed — an abort
    /// request, or "program step rejected" when a program tripped the
    /// envelope.
    Abort {
        /// The device that latched.
        device: DeviceId,
        /// Why, verbatim.
        reason: String,
        /// Device time of the abort.
        t: f64,
    },
    /// An operator cleared the device's latch.
    ClearAbort {
        /// The device that was unlatched.
        device: DeviceId,
        /// Device time of the clear.
        t: f64,
    },
    /// The control loop advanced by `dt` seconds, to device time `t`.
    Tick {
        /// How far the loop advanced.
        dt: f64,
        /// Device time after the advance.
        t: f64,
    },
    /// Operator-side physics injection ([`Lab::disturb`]): the channel
    /// took `value` from the world, not from a command. No path reachable
    /// through [`MhsClient`] ever produces this entry.
    Disturb {
        /// The device the world acted on.
        device: DeviceId,
        /// The channel the world changed.
        channel: String,
        /// The value physics imposed.
        value: MhsValue,
        /// Device time of the disturbance.
        t: f64,
    },
}

/// The channel named `name` in either list of `manifest`, preferring the
/// writable entry when a read/write channel is listed twice. (`validate`
/// has already checked that the two entries agree.)
fn channel_of<'a>(manifest: &'a DeviceManifest, name: &str) -> Option<&'a Channel> {
    manifest
        .writable
        .iter()
        .find(|c| c.name == name)
        .or_else(|| manifest.readable.iter().find(|c| c.name == name))
}

/// Is `value` something `channel` can hold at all — finite, and of the
/// channel's [`ChannelKind`]? Shape only: the envelope (range, limit,
/// rate) is checked separately, and only for commands. `key` names the
/// channel for the error (`device:channel`).
///
/// The same sanity check serves commands, the initial state and
/// operator-side `disturb`: a value that is not finite or not of the
/// channel's kind is not something the world can produce on that channel,
/// and it is certainly not something a command may put there.
fn check_value(channel: &Channel, key: &str, value: &MhsValue) -> MhsResult<()> {
    if let MhsValue::Float(v) = value {
        if !v.is_finite() {
            return Err(MhsError::BadValue(format!(
                "{key}: NaN and infinities are never values"
            )));
        }
    }
    if !channel.kind.accepts(value) {
        return Err(MhsError::BadValue(format!(
            "{key}: channel is {:?}, got {value:?}",
            channel.kind
        )));
    }
    Ok(())
}

/// One simulated device: its manifest, the channel state it currently
/// holds, the write-rate bookkeeping, its first-order dynamics and its
/// latch.
///
/// A `SimDevice` exists only through [`SimDevice::new`], which validates
/// the manifest and the initial state before anything is served. It has
/// no clock of its own — time is passed in by the caller — and no journal;
/// both belong to the [`Lab`] that hosts it.
#[derive(Debug, Clone)]
pub struct SimDevice {
    manifest: DeviceManifest,
    /// channel -> current value
    state: BTreeMap<String, MhsValue>,
    /// channel -> last write time (rate limiting)
    last_write: BTreeMap<String, f64>,
    /// first-order dynamics: (lagging channel, toward-channel, tau)
    lag: Vec<(String, String, f64)>,
    /// Why the device latched, once it has.
    aborted: Option<String>,
}

impl SimDevice {
    /// Build a simulated device from a manifest and its initial state
    /// (`channel -> value`). Nothing is served until every check passes:
    ///
    /// 1. the manifest must [`validate`](DeviceManifest::validate) — else
    ///    [`MhsError::Transport`] (`invalid manifest: …`), because a
    ///    manifest that fails is not a weaker envelope, it is a hazard
    ///    that looks like one (A-14);
    /// 2. every state key must name a declared channel (readable or
    ///    writable) — else [`MhsError::BadValue`]; state nobody can read
    ///    is state nobody can check;
    /// 3. every state value must be finite and of its channel's
    ///    [`ChannelKind`] — else [`MhsError::BadValue`], the same rule a
    ///    command and a disturbance obey;
    /// 4. every writable channel with no state entry starts at the value
    ///    [`park_of`](DeviceManifest::park_of) names for it: a device starts
    ///    parked (zero inside its bound, that bound's floor otherwise, the
    ///    declared `park` where there is no numeric axis). Any other channel
    ///    left out of `state` has no value and reads `Null`.
    ///
    /// First-order dynamics are added afterwards with
    /// [`with_lag`](Self::with_lag), which checks them.
    pub fn new(manifest: DeviceManifest, state: BTreeMap<String, MhsValue>) -> MhsResult<Self> {
        manifest
            .validate()
            .map_err(|e| MhsError::Transport(format!("invalid manifest: {e}")))?;
        let id = &manifest.device_id;
        for (channel, value) in &state {
            let ch = channel_of(&manifest, channel).ok_or_else(|| {
                MhsError::BadValue(format!("state key '{channel}' is not a channel of {id}"))
            })?;
            check_value(ch, &format!("{id}:{channel}"), value)?;
        }
        let mut state = state;
        for ch in &manifest.writable {
            if !state.contains_key(&ch.name) {
                if let Some(park) = manifest.park_of(ch) {
                    state.insert(ch.name.clone(), park);
                }
            }
        }
        Ok(SimDevice {
            manifest,
            state,
            last_write: BTreeMap::new(),
            lag: Vec::new(),
            aborted: None,
        })
    }

    /// Add one first-order link: on every [`step`](Self::step) (hence
    /// every [`Lab::tick`]), `actual` relaxes toward `source` with time
    /// constant `tau_s` seconds — a bath temperature following its
    /// setpoint, a stage position following its target. Builder-style;
    /// call it once per lagging channel.
    ///
    /// Nothing moves until the device is stepped, so a written setpoint is
    /// visible immediately but the physical quantity it drives only
    /// follows when time passes.
    ///
    /// Refused with [`MhsError::BadValue`] when `actual` or `source` names
    /// no declared channel, when either is not a number channel (the
    /// relaxation writes a number, and a channel of another kind would
    /// refuse it), or when `tau_s` is not a finite positive number — a
    /// zero or negative time constant would teleport the channel, and NaN
    /// would poison it forever.
    pub fn with_lag(self, actual: &str, source: &str, tau_s: f64) -> MhsResult<Self> {
        let id = &self.manifest.device_id;
        for (field, name) in [("actual", actual), ("source", source)] {
            match channel_of(&self.manifest, name) {
                None => {
                    return Err(MhsError::BadValue(format!(
                        "lag.{field} '{name}' is not a channel of {id}"
                    )))
                }
                Some(ch) if ch.kind != ChannelKind::Number => {
                    return Err(MhsError::BadValue(format!(
                        "lag.{field} '{name}' is a {:?} channel of {id}; a lagging channel must be a number",
                        ch.kind
                    )))
                }
                _ => {}
            }
        }
        if !(tau_s.is_finite() && tau_s > 0.0) {
            return Err(MhsError::BadValue(format!(
                "lag.tau_s must be a finite positive number, got {tau_s}"
            )));
        }
        let mut this = self;
        this.lag
            .push((actual.to_string(), source.to_string(), tau_s));
        Ok(this)
    }

    /// The manifest this device enforces.
    pub fn manifest(&self) -> &DeviceManifest {
        &self.manifest
    }

    /// The value the channel currently holds, or `None` when it has never
    /// held one (a read of such a channel returns `Null`).
    pub fn value(&self, channel: &str) -> Option<&MhsValue> {
        self.state.get(channel)
    }

    /// Has the device latched? A latched device refuses every command
    /// until an operator clears it.
    pub fn is_latched(&self) -> bool {
        self.aborted.is_some()
    }

    /// Why the device latched — the first reason it was given, verbatim —
    /// or `None` while it is unlatched.
    pub fn latch_reason(&self) -> Option<&str> {
        self.aborted.as_deref()
    }

    /// Operator-side: put `value` on `channel` directly, without asking
    /// the envelope. This is what [`Lab::disturb`] does to the device: it
    /// bypasses the range, the enforced limit, the write rate and the
    /// interlock grant, it reaches readable channels (the ones no command
    /// could), and it works on a latched device — the latch stops
    /// commands, not reality.
    ///
    /// What it does not bypass: the channel must exist (readable or
    /// writable), else [`MhsError::Unknown`]; and the value must be finite
    /// and of the channel's [`ChannelKind`], else [`MhsError::BadValue`].
    /// Physics can put a number outside the envelope on a channel; it
    /// cannot put a string where a number belongs, and NaN is never a
    /// reading.
    ///
    /// This method does not journal. Through a [`Lab`], prefer
    /// [`disturb`](Lab::disturb), which records the disturbance.
    pub fn set_state(&mut self, channel: &str, value: MhsValue) -> MhsResult<()> {
        let key = format!("{}:{}", self.manifest.device_id, channel);
        let ch =
            channel_of(&self.manifest, channel).ok_or_else(|| MhsError::Unknown(key.clone()))?;
        check_value(ch, &key, &value)?;
        self.state.insert(channel.to_string(), value);
        Ok(())
    }

    /// Decide whether a write may land. The order is the contract:
    ///
    /// 1. latched? → `Aborted`
    /// 2. channel exists and is writable? → `Unknown`
    /// 3. value is sane for the channel? → `BadValue` (non-finite numbers;
    ///    values of the wrong [`ChannelKind`])
    /// 4. inside the declared range / enforced limit / write rate? →
    ///    `SafetyViolation`
    /// 5. destructive and ungranted? → `GrantRequired`
    ///
    /// The envelope (3–4) is checked BEFORE the interlock (5) on purpose:
    /// an out-of-limit value is wrong no matter who is asking, and telling
    /// an agent "get a grant" when the real problem is "250 µL overflows
    /// the well" sends it down the wrong recovery path.
    ///
    /// The write rate (4) is a minimum spacing between accepted writes: a
    /// write is refused when less than `1 / hz` seconds have passed since
    /// the last one the device accepted, and that includes *no* time at
    /// all. Two commands in the same instant are two commands, and a
    /// limiter that let a burst through because the clock had not moved
    /// would not be limiting anything.
    ///
    /// Public so that another transport can reuse the exact rule the
    /// conformance suite pins. `now` is the device time of the write and
    /// `has_grant` whether the caller holds an interlock grant for this
    /// channel; the check never mutates the device.
    pub fn enforce(
        &self,
        channel: &str,
        value: &MhsValue,
        now: f64,
        has_grant: bool,
    ) -> MhsResult<()> {
        let key = format!("{}:{}", self.manifest.device_id, channel);
        if let Some(reason) = &self.aborted {
            return Err(MhsError::Aborted(reason.clone()));
        }
        let ch = self
            .manifest
            .writable
            .iter()
            .find(|c| c.name == channel)
            .ok_or_else(|| MhsError::Unknown(key.clone()))?;
        let limit = self.manifest.safety.channel_limits.get(channel);
        check_value(ch, &key, value)?;
        // Range and limit apply to the numeric view: numbers, and the
        // index form of an enum value. Integers are compared exactly
        // (see `interval_contains`). An enum written by name is not
        // range-checked (names are checked against nothing yet — A-11).
        let numeric = value.as_f64();
        if let (Some(_), Some(range)) = (numeric, ch.range) {
            if !interval_contains(value, range.0, range.1) {
                return Err(MhsError::SafetyViolation(
                    key,
                    format!("value {value:?} outside declared range {range:?}"),
                ));
            }
        }
        if let (Some(_), Some(limit)) = (numeric, limit) {
            if !interval_contains(value, limit.0, limit.1) {
                return Err(MhsError::SafetyViolation(
                    key,
                    format!("value {value:?} outside enforced limit {limit:?}"),
                ));
            }
        }
        if let (Some(prev), Some(&hz)) = (
            self.last_write.get(channel),
            self.manifest.safety.max_write_rate_hz.get(channel),
        ) {
            // `prev` is the time of the last ACCEPTED write, so a refused
            // write never widens or shortens the window. The clock never
            // goes backwards, so `now - prev < period` also covers the
            // same-instant burst.
            if hz > 0.0 && (now - *prev) < 1.0 / hz {
                return Err(MhsError::SafetyViolation(
                    key,
                    format!("write rate exceeds {hz} Hz"),
                ));
            }
        }
        if ch.destructive && self.manifest.safety.destructive_requires_grant && !has_grant {
            // The simulator resolves grants at transport level (A-7): the
            // controller's interlock hold is what unlocks the channel.
            return Err(MhsError::GrantRequired(format!("{key} is destructive")));
        }
        Ok(())
    }

    /// The channel's current value as a [`Sample`] stamped `t`. Any
    /// declared channel (readable or writable) can be read, latched or
    /// not: an operator can inspect a latched device. A channel with no
    /// value reads `Null`. [`MhsError::Unknown`] for a channel the
    /// manifest does not declare.
    pub fn sample(&self, channel: &str, t: f64) -> MhsResult<Sample> {
        let known = self.manifest.readable.iter().any(|c| c.name == channel)
            || self.manifest.writable.iter().any(|c| c.name == channel);
        if !known {
            return Err(MhsError::Unknown(format!(
                "{}:{}",
                self.manifest.device_id, channel
            )));
        }
        Ok(Sample {
            device: self.manifest.device_id.clone(),
            channel: channel.to_string(),
            value: self.state.get(channel).cloned().unwrap_or(MhsValue::Null),
            t,
        })
    }

    /// Advance the device's dynamics by `dt` seconds: every lag pair added
    /// with [`with_lag`](Self::with_lag) relaxes its `actual` toward its
    /// `source` by the fraction `1 - e^(-dt/τ)`.
    ///
    /// A `dt` that is not a finite positive number moves nothing — the
    /// same guard [`Lab::tick`] applies to the clock, so a device stepped
    /// by hand cannot have a lagging channel poisoned by NaN. A lagging
    /// channel with no value yet starts from `0`; a source with no numeric
    /// value is a source that does not move the channel.
    pub fn step(&mut self, dt: f64) {
        if !(dt.is_finite() && dt > 0.0) {
            return;
        }
        // first-order relaxation: each lag pair relaxes toward its source
        for (target_ch, src, tau) in &self.lag {
            let cur = self
                .state
                .get(target_ch)
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let goal = self.state.get(src).and_then(|v| v.as_f64()).unwrap_or(cur);
            let relaxed = cur + (goal - cur) * (1.0 - (-dt / tau).exp());
            // Physics can be driven to absurd magnitudes by a disturbance
            // (±1e308 on a lag pair overflows `goal - cur`), but a channel
            // never holds a non-finite value: the actual stays where it was.
            if relaxed.is_finite() {
                self.state
                    .insert(target_ch.clone(), MhsValue::Float(relaxed));
            }
        }
    }

    /// Park every writable channel at the value
    /// [`DeviceManifest::park_of`] names for it (A-9): zero when its bound
    /// contains zero (a joint rests at 0°, it is not commanded to -90°),
    /// otherwise that bound's floor — the declared `range`, or the limit in
    /// `channel_limits` where there is no range (a heater or pump goes to its
    /// minimum) — or the `park` the manifest declares for a kind with no
    /// numeric axis. An estop that leaves an enable live is not an estop, so a
    /// writable channel is never simply left as it is, and every value stored
    /// here passes the same [`envelope_allows`](DeviceManifest::envelope_allows)
    /// gate a command write does: a park the envelope would refuse cannot be
    /// written by a teardown either. This is what
    /// [`abort`](MhsClient::abort) does to a device; clearing the latch
    /// afterwards does not un-park them.
    pub fn park(&mut self) {
        // Every park is computed from the manifest rule, then put through
        // the same envelope gate a command write passes. An estop that
        // stored a value a write would be refused for has moved the
        // mechanism past the envelope, which is the thing A-9 exists to
        // prevent; the gate is here so that cannot happen by construction
        // rather than by trust in validate().
        let parks: Vec<(String, MhsValue)> = self
            .manifest
            .writable
            .iter()
            .filter_map(|ch| {
                let park = self.manifest.park_of(ch)?;
                self.manifest
                    .envelope_allows(ch, &park)
                    .then(|| (ch.name.clone(), park))
            })
            .collect();
        for (name, park) in parks {
            self.state.insert(name, park);
        }
    }
}

/// In-memory MHS transport: a set of simulated devices on one bus, with
/// full safety enforcement and an append-only journal. `clock` advances
/// only via [`tick`](Self::tick).
///
/// What a write must get past, in order (see [`SimDevice::enforce`]): not
/// latched → the channel exists and is writable → the value is finite and
/// of the channel's kind → inside range, limit and write rate → a grant,
/// if the channel is destructive. A refused write changes nothing — not
/// the value, not the clock, not the rate-limit bookkeeping.
///
/// Grants are held per `(device, channel)` and are transport-level state
/// (A-7). Releasing a grant that is not held is a no-op that returns `Ok`:
/// teardown must be idempotent, and "forget everything about X" may not
/// fail because X was already forgotten. For the same reason `release_grant`
/// does not check that the device exists.
///
/// Latches are first-out. The reason that stopped a device is the one it
/// keeps: aborting an already-latched device changes nothing and its
/// receipt carries the original reason, so a refused command can never
/// rewrite why the machine stopped. An abort parks every writable channel at
/// the value its own envelope accepts (A-9); clearing the latch
/// ([`clear_abort`](Self::clear_abort)) does not un-park them.
///
/// Two operator-side actions are deliberately NOT on [`MhsClient`], because
/// an agent must never perform them: [`clear_abort`](Self::clear_abort) and
/// [`disturb`](Self::disturb).
///
/// [`Lab::new`] assembles the pre-built six-device mock lab;
/// [`Lab::empty`] and [`Lab::from_devices`] build any other.
#[derive(Debug, Clone)]
pub struct Lab {
    devices: BTreeMap<DeviceId, SimDevice>,
    /// Held interlock grants: (device, channel). Destructive writes are
    /// refused without one (A-7).
    grants: BTreeSet<(DeviceId, String)>,
    /// The transport's device clock, in seconds. It starts at `0.0` and
    /// moves only when [`tick`](Self::tick) (hence
    /// [`poll`](MhsClient::poll)) is called with a finite positive `dt`, so
    /// every device in the lab shares one monotonic time base — and a
    /// refused tick leaves it exactly where it was.
    pub clock: f64,
    /// Everything that happened, in order: every accepted write, every
    /// read, every abort and clear, every tick and every
    /// [`disturb`](Self::disturb). Public so TICK_monotonicity and
    /// VIEW_purity can be probed from outside and a scenario can assert on
    /// exactly which commands reached a device. Append-only by convention:
    /// nothing in the simulator ever edits or removes an entry.
    pub journal: Vec<JournalEntry>,
}

impl Lab {
    /// A lab with no devices, at `t = 0`, no grants held, an empty
    /// journal. Add devices with [`add_device`](Self::add_device) or build
    /// the whole set at once with [`Lab::from_devices`].
    pub fn empty() -> Self {
        Lab {
            devices: BTreeMap::new(),
            grants: BTreeSet::new(),
            clock: 0.0,
            journal: Vec::new(),
        }
    }

    /// A lab hosting exactly `devices`, at `t = 0`, no grants held, an
    /// empty journal. Refused with [`MhsError::BadValue`] when two devices
    /// share a `device_id` — on a transport, an id has to name one device
    /// or no command, grant or abort can be routed — in which case no lab
    /// is built at all.
    pub fn from_devices(devices: Vec<SimDevice>) -> MhsResult<Self> {
        let mut lab = Lab::empty();
        for device in devices {
            lab.add_device(device)?;
        }
        Ok(lab)
    }

    /// Put a device on the lab. Refused with [`MhsError::BadValue`] when a
    /// device with the same `device_id` is already hosted, and then the
    /// lab is exactly as it was. The device's manifest and state were
    /// validated when it was built ([`SimDevice::new`]); nothing is
    /// re-checked here.
    pub fn add_device(&mut self, device: SimDevice) -> MhsResult<()> {
        let id = device.manifest.device_id.clone();
        if self.devices.contains_key(&id) {
            return Err(MhsError::BadValue(format!("duplicate device id '{id}'")));
        }
        self.devices.insert(id, device);
        Ok(())
    }

    /// The device with this id, to inspect its manifest, state and latch.
    pub fn device(&self, id: &DeviceId) -> Option<&SimDevice> {
        self.devices.get(id)
    }

    /// The device with this id, mutably. This reaches the operator-side
    /// methods of [`SimDevice`] — [`set_state`](SimDevice::set_state),
    /// [`park`](SimDevice::park), [`step`](SimDevice::step) — which change
    /// the device WITHOUT journaling. When the journal should show the
    /// change, use [`disturb`](Self::disturb) instead.
    pub fn device_mut(&mut self, id: &DeviceId) -> Option<&mut SimDevice> {
        self.devices.get_mut(id)
    }

    /// Advance the machine control loop by `dt` seconds — the machine side
    /// of quilt's TICK. Returns the new device clock.
    ///
    /// The device clock only advances (TICK_monotonicity): `dt` must be a
    /// finite number greater than zero. Zero, negative, NaN and ±∞ are
    /// [`MhsError::NotMonotonic`] and leave the clock exactly where it was —
    /// NaN in particular would otherwise poison the clock forever, since
    /// `NaN <= 0.0` is false and every later comparison against it is too.
    ///
    /// Every first-order channel then relaxes toward its target by
    /// `1 - e^(-dt/τ)`: nothing moves until the loop is stepped, so a
    /// written setpoint is visible immediately but the physical quantity it
    /// drives (a temperature, a stage position) only follows when time
    /// passes. Journaled as a [`JournalEntry::Tick`].
    pub fn tick(&mut self, dt: f64) -> MhsResult<f64> {
        let next = self.clock + dt;
        // A step whose sum is not finite is refused for the same reason NaN
        // is: an infinite clock poisons every later timestamp, and it
        // silently switches the write-rate limiter off (inf - inf is NaN,
        // and NaN compares false against every period).
        if !(dt.is_finite() && dt > 0.0 && next.is_finite()) {
            return Err(MhsError::NotMonotonic);
        }
        self.clock = next;
        for dev in self.devices.values_mut() {
            dev.step(dt);
        }
        self.journal.push(JournalEntry::Tick { dt, t: self.clock });
        Ok(self.clock)
    }

    /// Operator-side action: clear a device's abort latch so it accepts
    /// commands again. NOT on the [`MhsClient`] trait on purpose — an agent
    /// does not unlatch its own abort; a human decides when a latched
    /// machine may be driven again.
    ///
    /// Clearing the latch does not restore anything the abort changed:
    /// channels stay parked where [`abort`](MhsClient::abort) put them. No
    /// grant survives the clear — the abort already dropped them, a grant
    /// cannot be taken while latched (A-13), and this drops any that a
    /// transport-level caller might have re-inserted, so an operator's
    /// clear is a full reset of the interlocks. Returns
    /// [`MhsError::Unknown`] for a device the transport does not have.
    /// Journaled as a [`JournalEntry::ClearAbort`].
    pub fn clear_abort(&mut self, device: &DeviceId) -> MhsResult<()> {
        let dev = self
            .devices
            .get_mut(device)
            .ok_or_else(|| MhsError::Unknown(device.clone()))?;
        dev.aborted = None;
        self.grants.retain(|(d, _)| d != device);
        self.journal.push(JournalEntry::ClearAbort {
            device: device.clone(),
            t: self.clock,
        });
        Ok(())
    }

    /// Number of accepted writes in the journal (VIEW_purity probes read
    /// this before and after reads: a pure read adds none). Refused writes
    /// and disturbances are not counted — nothing reached the device.
    pub fn write_count(&self) -> usize {
        self.journal
            .iter()
            .filter(|e| matches!(e, JournalEntry::Write { .. }))
            .count()
    }

    /// Number of reads in the journal. Reads are journaled but never
    /// change state; this exists so a test can prove that a view really
    /// went to the device (and that nothing else did).
    pub fn read_count(&self) -> usize {
        self.journal
            .iter()
            .filter(|e| matches!(e, JournalEntry::Read { .. }))
            .count()
    }

    /// Operator-side physics injection: set a channel's value directly.
    ///
    /// This is how a scenario makes the *world* misbehave — a lock breaks,
    /// a door blows open, a chamber drifts — without asking the envelope
    /// for permission, because physics does not. It therefore bypasses the
    /// range, the enforced limit, the write rate and the interlock grant,
    /// and it works on readable channels (`lock.state`,
    /// `chamber.temperature`): those are exactly the ones no command could
    /// ever reach. It also works on a latched device — the latch stops
    /// commands, not reality.
    ///
    /// What it does NOT bypass:
    ///
    /// - the channel must exist on the device (readable or writable), else
    ///   [`MhsError::Unknown`]; an unknown device is `Unknown` too;
    /// - the value must be a value at all — finite, and of the channel's
    ///   [`ChannelKind`] — else [`MhsError::BadValue`]. Physics can put a
    ///   number outside the envelope on a channel; it cannot put a string
    ///   where a number belongs, and NaN is never a reading.
    ///
    /// It is not a command: it does not touch the write-rate bookkeeping
    /// (a later command is neither blocked nor admitted because of it), it
    /// is not counted by [`write_count`](Self::write_count), and it is
    /// journaled as its own [`JournalEntry::Disturb`] so an audit can tell
    /// the world's doing from the agent's.
    ///
    /// Fault injection is a simulator/operator affordance (A-15). It is
    /// on the [`MhsClient`] trait only so that the scenario runner can
    /// drive it through any transport, with a default of "unsupported";
    /// transports facing real hardware must not implement it, and no
    /// agent-facing surface (MCP tools, agent CLI commands) ever exposes
    /// it: an agent that could call this could step around every limit
    /// the device enforces. Returns the resulting sample, as a read of
    /// the channel would.
    pub fn disturb(
        &mut self,
        device: &DeviceId,
        channel: &str,
        value: MhsValue,
    ) -> MhsResult<Sample> {
        let t = self.clock;
        let dev = self
            .devices
            .get_mut(device)
            .ok_or_else(|| MhsError::Unknown(device.clone()))?;
        dev.set_state(channel, value.clone())?;
        self.journal.push(JournalEntry::Disturb {
            device: device.clone(),
            channel: channel.to_string(),
            value: value.clone(),
            t,
        });
        Ok(Sample {
            device: device.clone(),
            channel: channel.to_string(),
            value,
            t,
        })
    }
}

impl Default for Lab {
    fn default() -> Self {
        Self::new()
    }
}

impl MhsClient for Lab {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        Ok(self.devices.keys().cloned().collect())
    }

    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        Ok(self
            .devices
            .get(device)
            .ok_or_else(|| MhsError::Unknown(device.clone()))?
            .manifest
            .clone())
    }

    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        let t = self.clock;
        let dev = self
            .devices
            .get(device)
            .ok_or_else(|| MhsError::Unknown(device.clone()))?;
        let s = dev.sample(channel, t)?;
        self.journal.push(JournalEntry::Read {
            device: device.clone(),
            channel: channel.to_string(),
            t,
        });
        Ok(s)
    }

    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        let t = self.clock;
        let has_grant = self.grants.contains(&(device.clone(), channel.to_string()));
        // enforce + apply atomically
        {
            let dev = self
                .devices
                .get(device)
                .ok_or_else(|| MhsError::Unknown(device.clone()))?;
            dev.enforce(channel, &value, t, has_grant)?;
        }
        let dev = self
            .devices
            .get_mut(device)
            .ok_or_else(|| MhsError::Unknown(device.clone()))?;
        dev.state.insert(channel.to_string(), value.clone());
        dev.last_write.insert(channel.to_string(), t);
        self.journal.push(JournalEntry::Write {
            device: device.clone(),
            channel: channel.to_string(),
            value,
            t,
        });
        dev.sample(channel, t)
    }

    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        let mut done = 0;
        for (i, step) in steps.iter().enumerate() {
            match self.write(&step.device, &step.channel, step.value.clone()) {
                Ok(_) => done += 1,
                Err(e) => {
                    // All-or-abort: latch every device the program TOUCHED,
                    // meaning the devices of the steps that ran — including
                    // the one that was just refused. A step after the
                    // failure never reached its device, so that device is
                    // left alone: aborting PARKS a device's writables, and
                    // doing that to a machine the failed program never
                    // commanded would be a side effect, not a safety measure.
                    let touched: BTreeSet<DeviceId> =
                        steps[..=i].iter().map(|s| s.device.clone()).collect();
                    for d in touched {
                        let _ = self.abort(&d, "program step rejected");
                    }
                    return Ok(ProgramReceipt {
                        accepted_steps: done,
                        completed: false,
                        abort_reason: Some(e.to_string()),
                    });
                }
            }
        }
        Ok(ProgramReceipt {
            accepted_steps: done,
            completed: true,
            abort_reason: None,
        })
    }

    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        if reason.trim().is_empty() {
            return Err(MhsError::BadValue(
                "an abort must say why: the reason is what the operator reads".into(),
            ));
        }
        let dev = self
            .devices
            .get_mut(device)
            .ok_or_else(|| MhsError::Unknown(device.clone()))?;
        // First-out: the reason that latched the device is the one an
        // operator needs — it says what actually stopped the machine. A
        // later abort on an already-latched device (a program stepping on
        // it, a FORGET arriving after the estop) must not rewrite it,
        // re-park the channels (a disturbance since the latch is reality,
        // and parking is not), or add a second Abort to the journal. It
        // reports the latch as it stands.
        if let Some(first) = &dev.aborted {
            return Ok(AbortReceipt {
                device: device.clone(),
                reason: first.clone(),
                latched: true,
            });
        }
        dev.aborted = Some(reason.to_string());
        // An abort is a safety teardown: every interlock on this device is
        // dropped with it. Grants are earned, never inherited across a
        // latch — otherwise a destructive write would sail through, with
        // no new grant, the moment an operator cleared the abort.
        self.grants.retain(|(d, _)| d != device);
        // Safety teardown (A-9): park every writable channel at the value its
        // own envelope accepts — zero when its bound contains zero (a joint
        // rests at 0°, it is not commanded to -90°), otherwise that bound's
        // floor, the declared park where there is no numeric axis. No writable
        // channel is left where the last command put it.
        dev.park();
        let receipt = AbortReceipt {
            device: device.clone(),
            reason: reason.to_string(),
            latched: true,
        };
        self.journal.push(JournalEntry::Abort {
            device: device.clone(),
            reason: reason.to_string(),
            t: self.clock,
        });
        Ok(receipt)
    }

    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        let dev = self
            .devices
            .get(device)
            .ok_or_else(|| MhsError::Unknown(device.clone()))?;
        // A grant cannot be taken "through" a latch (A-13): if it could, an
        // agent could re-arm a destructive channel on an estopped device
        // and have it fire the moment an operator cleared the latch.
        if let Some(reason) = &dev.aborted {
            return Err(MhsError::Aborted(reason.clone()));
        }
        self.grants.insert((device.clone(), channel.to_string()));
        Ok(())
    }

    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.grants.remove(&(device.clone(), channel.to_string()));
        Ok(())
    }

    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        self.tick(dt)
    }

    fn disturb(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        Lab::disturb(self, device, channel, value)
    }

    /// The exact answer, where the trait's default can only read the
    /// manifest: the device runs its real envelope check
    /// ([`SimDevice::enforce`]) on `value`, at the lab's clock, with the
    /// grants actually held, and the report is what a write would be told.
    /// Nothing is touched — no state, no clock, no rate-limit entry, no
    /// journal entry.
    ///
    /// What that sees and the default cannot:
    ///
    /// - **the latch**: a latched device answers [`MhsError::Aborted`],
    ///   exactly as a write would — "would this value be accepted" has no
    ///   answer on a device that refuses everything;
    /// - **the write rate**: a preflight right after a write on a
    ///   rate-limited channel reports the rate violation;
    /// - **grants**: an ungranted destructive channel is `accepted` with
    ///   `requires_grant`, because the value itself is fine and a grant may
    ///   be held later; `requires_grant` stays true with a grant held, since
    ///   the channel is destructive whatever the transport currently holds.
    ///
    /// A refused value carries the one reason the device checks first — the
    /// message a write would return, not a list of everything wrong with
    /// the value. An unknown device or channel is [`MhsError::Unknown`].
    fn preflight(
        &mut self,
        device: &DeviceId,
        channel: &str,
        value: MhsValue,
    ) -> MhsResult<PreflightReport> {
        let has_grant = self.grants.contains(&(device.clone(), channel.to_string()));
        let dev = self
            .devices
            .get(device)
            .ok_or_else(|| MhsError::Unknown(device.clone()))?;
        let requires_grant = dev
            .manifest()
            .writable
            .iter()
            .any(|c| c.name == channel && c.destructive)
            && dev.manifest().safety.destructive_requires_grant;
        let verdict = |accepted, violations, requires_grant| PreflightReport {
            accepted,
            violations,
            requires_grant,
        };
        match dev.enforce(channel, &value, self.clock, has_grant) {
            Ok(()) => Ok(verdict(true, Vec::new(), requires_grant)),
            Err(MhsError::GrantRequired(_)) => Ok(verdict(true, Vec::new(), true)),
            Err(MhsError::SafetyViolation(_, why)) | Err(MhsError::BadValue(why)) => {
                Ok(verdict(false, vec![why], requires_grant))
            }
            // `Aborted` (the device is latched) and `Unknown` (the channel
            // is not a writable one) are not verdicts on the value: they
            // pass through as the errors they are, as does anything else.
            Err(other) => Err(other),
        }
    }
}
