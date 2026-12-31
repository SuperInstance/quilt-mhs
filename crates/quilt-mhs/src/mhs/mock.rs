//! MockMHS — a complete in-memory MHS implementation so the entire quilt
//! bridge runs TODAY: no hardware, no real SDK, no network. Six devices,
//! each modeled on something the announcement or its partner list names
//! (MHS-SPEC-WATCH.md F12, F13, F16):
//!
//! - [`mock_arm`] — a robot arm joint: the announcement's canonical
//!   "limiting the speeds and angles it may use" example (F13).
//! - [`mock_thermal`] — a first-order thermal bath: literally the
//!   announcement's read ("get temperature") / write ("set temperature")
//!   examples (F6).
//! - [`mock_incubator`] — a CO2 incubator, the cell-biology canonical.
//! - [`mock_microscope`] — an inverted microscope stage and camera.
//! - [`mock_plate_handler`] — a 96-well plate handler (HTS canonical).
//! - [`mock_laser`] — the QuEra-style Rydberg laser lock (F12).
//!
//! MockMHS *enforces* its declared envelope (violations reject and leave
//! state untouched), keeps an append-only journal (TICK_monotonicity,
//! VIEW_purity observable from outside), latches after abort, and steps
//! its own control loop via [`MockMHS::tick`](crate::mhs::mock::MockMHS::tick) — the machine side of
//! quilt's TICK.
//!
//! Two things are deliberately NOT on the [`MhsClient`] trait, because an
//! agent must never do them: [`MockMHS::clear_abort`] (an agent does not
//! unlatch its own abort) and [`MockMHS::disturb`] (physics does not ask
//! the envelope for permission). They exist so operators and scenarios can
//! put the lab into states an honest transport would never command.

use crate::mhs::client::MhsClient;
use crate::mhs::types::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One journaled device event; append-only. The journal is the mock's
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
    /// Operator-side physics injection ([`MockMHS::disturb`]): the channel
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

#[derive(Debug, Clone)]
struct MockDevice {
    manifest: DeviceManifest,
    /// channel -> current value
    state: BTreeMap<String, MhsValue>,
    /// channel -> last write time (rate limiting)
    last_write: BTreeMap<String, f64>,
    /// first-order dynamics: channel -> (tau, toward-channel)
    lag: Vec<(String, String, f64)>,
    aborted: Option<String>,
}

impl MockDevice {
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
    fn enforce(&self, channel: &str, value: &MhsValue, now: f64, has_grant: bool) -> MhsResult<()> {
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
        if let MhsValue::Float(v) = value {
            if !v.is_finite() {
                return Err(MhsError::BadValue(format!(
                    "{key}: NaN and infinities are never values"
                )));
            }
        }
        if !ch.kind.accepts(value) {
            return Err(MhsError::BadValue(format!(
                "{key}: channel is {:?}, got {value:?}",
                ch.kind
            )));
        }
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
            // The mock resolves grants at transport level (A-7): the
            // controller's interlock hold is what unlocks the channel.
            return Err(MhsError::GrantRequired(format!("{key} is destructive")));
        }
        Ok(())
    }

    fn sample(&self, channel: &str, t: f64) -> MhsResult<Sample> {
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
}

/// In-memory MHS transport: the six-device mock lab, with full safety
/// enforcement and an append-only journal. `clock` advances only via
/// [`tick`](Self::tick).
///
/// What a write must get past, in order (see `MockDevice::enforce`): not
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
/// rewrite why the machine stopped. An abort parks every ranged writable at
/// its range floor (A-9); clearing the latch
/// ([`clear_abort`](Self::clear_abort)) does not un-park them.
///
/// Two operator-side actions are deliberately NOT on [`MhsClient`], because
/// an agent must never perform them: [`clear_abort`](Self::clear_abort) and
/// [`disturb`](Self::disturb).
#[derive(Debug, Clone)]
pub struct MockMHS {
    devices: BTreeMap<DeviceId, MockDevice>,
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
    /// nothing in the mock ever edits or removes an entry.
    pub journal: Vec<JournalEntry>,
}

impl MockMHS {
    /// The pre-built lab: the six devices named in the module docs (each
    /// with its initial state and first-order dynamics — for example, the
    /// bath temperature relaxes toward the bath setpoint with a 20 s time
    /// constant), at `t = 0`, unlatched, no grants held, an empty journal.
    pub fn new() -> Self {
        let mut m = MockMHS {
            devices: BTreeMap::new(),
            grants: BTreeSet::new(),
            clock: 0.0,
            journal: Vec::new(),
        };
        m.add_device(
            mock_arm(),
            mock_arm_state(),
            vec![("joint1.angle".into(), "joint1.target".into(), 0.6)],
        );
        m.add_device(
            mock_thermal(),
            mock_thermal_state(),
            vec![("bath.temperature".into(), "bath.setpoint".into(), 20.0)],
        );
        m.add_device(
            mock_incubator(),
            mock_incubator_state(),
            vec![
                (
                    "chamber.temperature".into(),
                    "chamber.setpoint".into(),
                    30.0,
                ),
                ("chamber.co2".into(), "chamber.co2_setpoint".into(), 60.0),
                (
                    "chamber.humidity".into(),
                    "chamber.humidity_setpoint".into(),
                    90.0,
                ),
            ],
        );
        m.add_device(
            mock_microscope(),
            mock_microscope_state(),
            vec![
                ("stage.x".into(), "stage.x_target".into(), 0.05),
                ("stage.y".into(), "stage.y_target".into(), 0.05),
                ("objective.z".into(), "objective.z_target".into(), 0.02),
            ],
        );
        m.add_device(
            mock_plate_handler(),
            mock_plate_handler_state(),
            vec![
                ("arm.x".into(), "arm.x_target".into(), 0.1),
                ("arm.y".into(), "arm.y_target".into(), 0.1),
                ("arm.z".into(), "arm.z_target".into(), 0.1),
                (
                    "pipette.volume_ul".into(),
                    "pipette.volume_ul_target".into(),
                    0.5,
                ),
            ],
        );
        m.add_device(
            mock_laser(),
            mock_laser_state(),
            vec![
                ("piezo.voltage".into(), "piezo.target".into(), 0.02), // 20 ms τ
            ],
        );
        m
    }

    fn add_device(
        &mut self,
        manifest: DeviceManifest,
        state: BTreeMap<String, MhsValue>,
        lag: Vec<(String, String, f64)>,
    ) {
        // The mock lab is the reference for what a valid manifest looks
        // like; it must never ship one that `validate()` would reject.
        debug_assert!(
            manifest.validate().is_ok(),
            "invalid mock manifest: {:?}",
            manifest.validate().unwrap_err()
        );
        self.devices.insert(
            manifest.device_id.clone(),
            MockDevice {
                manifest,
                state,
                last_write: BTreeMap::new(),
                lag,
                aborted: None,
            },
        );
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
            // first-order relaxation: each lag pair relaxes toward its source
            for (target_ch, src, tau) in dev.lag.clone() {
                let cur = dev
                    .state
                    .get(&target_ch)
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                let goal = dev.state.get(&src).and_then(|v| v.as_f64()).unwrap_or(cur);
                let relaxed = cur + (goal - cur) * (1.0 - (-dt / tau).exp());
                dev.state.insert(target_ch, MhsValue::Float(relaxed));
            }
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
    /// It is NOT on the [`MhsClient`] trait and never will be: an agent
    /// that could call this could step around every limit the device
    /// enforces. It exists so operators and scenarios can inject faults.
    /// Returns the resulting sample, as a read of the channel would.
    pub fn disturb(
        &mut self,
        device: &DeviceId,
        channel: &str,
        value: MhsValue,
    ) -> MhsResult<Sample> {
        let t = self.clock;
        let key = format!("{device}:{channel}");
        let dev = self
            .devices
            .get_mut(device)
            .ok_or_else(|| MhsError::Unknown(device.clone()))?;
        let ch = dev
            .manifest
            .readable
            .iter()
            .chain(dev.manifest.writable.iter())
            .find(|c| c.name == channel)
            .ok_or_else(|| MhsError::Unknown(key.clone()))?;
        // Same value sanity as a command, for the same reason: a value that
        // is not finite or not of the channel's kind is not something the
        // world can produce on that channel.
        if let MhsValue::Float(v) = value {
            if !v.is_finite() {
                return Err(MhsError::BadValue(format!(
                    "{key}: NaN and infinities are never values"
                )));
            }
        }
        if !ch.kind.accepts(&value) {
            return Err(MhsError::BadValue(format!(
                "{key}: channel is {:?}, got {value:?}",
                ch.kind
            )));
        }
        dev.state.insert(channel.to_string(), value.clone());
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

impl Default for MockMHS {
    fn default() -> Self {
        Self::new()
    }
}

impl MhsClient for MockMHS {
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
        let dev = self.devices.get_mut(device).unwrap();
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
        // Safety teardown (A-9): park every ranged writable channel at its
        // park value — zero when the range contains zero (a joint rests
        // at 0°, it is not commanded to -90°), otherwise the range floor
        // (a heater or pump goes to its minimum). Channels without a
        // range are left as they are.
        for ch in &dev.manifest.writable {
            if let Some(park) = ch.park_as_value() {
                dev.state.insert(ch.name.clone(), park);
            }
        }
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
        MockMHS::disturb(self, device, channel, value)
    }
}

/// Initial state for the mock arm: joint at rest (`joint1.angle` and
/// `joint1.target` at 0°), nothing on the `load.cell`, gripper open
/// (`gripper.cmd` = 0). Pairs with [`mock_arm`], the announcement's
/// canonical "limiting the speeds and angles" example (F13).
pub fn mock_arm_state() -> BTreeMap<String, MhsValue> {
    [
        ("joint1.angle", 0.0),
        ("joint1.target", 0.0),
        ("load.cell", 0.0),
        ("gripper.cmd", 0.0),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), MhsValue::Float(v)))
    .collect()
}

/// The announcement's canonical robot-arm example: a vendor declares how an
/// AI may move a heavy arm safely, "limiting the speeds and angles it is
/// allowed to use" (TNW, 2026-08-27). Weight is the announcement's own
/// example of tag knowledge that lives in paper manuals today.
///
/// The envelope: `joint1.target` is limited to ±90° and to 10 commands per
/// second (the joint slews at 30°/s; the rate leaves headroom); `gripper.cmd`
/// is limited to 0..1 and is destructive — a full close can crush a sample
/// — so it needs an interlock grant. `joint1.angle` relaxes toward
/// `joint1.target` with a 0.6 s time constant. Initial state:
/// [`mock_arm_state`].
pub fn mock_arm() -> DeviceManifest {
    let mut channel_limits = BTreeMap::new();
    channel_limits.insert("joint1.target".to_string(), (-90.0, 90.0));
    channel_limits.insert("gripper.cmd".to_string(), (0.0, 1.0));
    let mut max_write_rate_hz = BTreeMap::new();
    max_write_rate_hz.insert("joint1.target".to_string(), 10.0);
    DeviceManifest {
        device_id: "mock-arm-01".into(),
        model: "MockArm S1".into(),
        firmware: "0.1.0-mock".into(),
        tags: vec![
            "Arm mass 18.5 kg; mount to a 400 kg granite slab before commanding joint1.".into(),
            "joint1 slew is 30 deg/s mechanical; the envelope enforces 10 Hz command rate to leave headroom.".into(),
            "gripper.cmd 1.0 is a hard close: samples may be crushed. Treat as destructive.".into(),
        ],
        readable: vec![
            Channel { name: "joint1.angle".into(), unit: Some("deg".into()), writable: false, range: Some((-90.0, 90.0)), destructive: false, ..Default::default() },
            Channel { name: "load.cell".into(), unit: Some("kg".into()), writable: false, range: Some((0.0, 5.0)), destructive: false, ..Default::default() },
        ],
        writable: vec![
            Channel { name: "joint1.target".into(), unit: Some("deg".into()), writable: true, range: Some((-90.0, 90.0)), destructive: false, ..Default::default() },
            Channel { name: "gripper.cmd".into(), unit: Some("frac".into()), writable: true, range: Some((0.0, 1.0)), destructive: true, ..Default::default() },
        ],
        safety: SafetyEnvelope { channel_limits, max_write_rate_hz, destructive_requires_grant: true, abort_supported: true },
        transport: "mock".into(),
    }
}

/// Initial state for the mock thermal bath: 22 °C everywhere (the bath and
/// its setpoint agree, so nothing moves until the setpoint is written) and
/// the pump off. Pairs with [`mock_thermal`], the announcement's own "get
/// temperature" / "set temperature" example (F6).
pub fn mock_thermal_state() -> BTreeMap<String, MhsValue> {
    [
        ("bath.temperature", 22.0),
        ("bath.setpoint", 22.0),
        ("pump.duty", 0.0),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), MhsValue::Float(v)))
    .collect()
}

/// The announcement's read/write examples verbatim: "get temperature" /
/// "set temperature", on a first-order thermal bath.
///
/// The envelope: `bath.setpoint` and `pump.duty` are limited to 0..100, no
/// write-rate limit, no destructive channel — the simplest device in the
/// lab, and the one with the least to trip over. `bath.temperature` relaxes
/// toward `bath.setpoint` with a 20 s time constant. Initial state:
/// [`mock_thermal_state`].
pub fn mock_thermal() -> DeviceManifest {
    let mut channel_limits = BTreeMap::new();
    channel_limits.insert("bath.setpoint".to_string(), (0.0, 100.0));
    channel_limits.insert("pump.duty".to_string(), (0.0, 100.0));
    DeviceManifest {
        device_id: "mock-thermal-01".into(),
        model: "MockBath T1".into(),
        firmware: "0.1.0-mock".into(),
        tags: vec![
            "Water bath, 2 L. Boils dry above 100 degC setpoint — never command above 95 for unattended runs.".into(),
        ],
        readable: vec![
            Channel { name: "bath.temperature".into(), unit: Some("degC".into()), writable: false, range: Some((0.0, 100.0)), destructive: false, ..Default::default() },
        ],
        writable: vec![
            Channel { name: "bath.setpoint".into(), unit: Some("degC".into()), writable: true, range: Some((0.0, 100.0)), destructive: false, ..Default::default() },
            Channel { name: "pump.duty".into(), unit: Some("%".into()), writable: true, range: Some((0.0, 100.0)), destructive: false, ..Default::default() },
        ],
        safety: SafetyEnvelope { channel_limits, max_write_rate_hz: BTreeMap::new(), destructive_requires_grant: true, abort_supported: true },
        transport: "mock".into(),
    }
}

// ──────────────────────────────────────────────────────────────────────
// Three more canonical devices: incubator, microscope, plate-handler. All
// modeled on products in the MHS partner list (MHS-SPEC-WATCH F16).
// ──────────────────────────────────────────────────────────────────────

/// Initial state for the CO2 incubator: the standard mammalian cell-culture
/// environment at rest — 37 °C, 5 % CO2, 95 % humidity — with the
/// temperature and CO2 setpoints equal to their measurements, the humidity
/// setpoint unset (it reads `Null` until first written; the humidity then
/// holds at 95 %), and the door locked (`door.lock` = 0). Pairs with
/// [`mock_incubator`].
pub fn mock_incubator_state() -> BTreeMap<String, MhsValue> {
    [
        ("chamber.temperature", 37.0),
        ("chamber.setpoint", 37.0),
        ("chamber.co2", 5.0),
        ("chamber.co2_setpoint", 5.0),
        ("chamber.humidity", 95.0),
        ("door.lock", 0.0),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), MhsValue::Float(v)))
    .collect()
}

/// CO2 incubator — the canonical cell-biology device. Modeled on the
/// Thermo Fisher Heracell VIOS / Eppendorf New Brunswick S41i line.
/// 5% CO2 at 37°C, 95% humidity — the standard mammalian cell culture
/// environment. Door lock is destructive (you don't want to unlatch a
/// 37°C, 5% CO2 chamber during a long experiment).
///
/// The envelope: temperature setpoint 5..50 °C at no more than 1 command
/// per second (the gas mass is large and overshoot kills cells); CO2
/// setpoint 0..20 %; humidity setpoint 60..100 % RH; `door.lock` 0..1 and
/// destructive. Each measurement relaxes toward its setpoint (30 s, 60 s,
/// 90 s). Initial state: [`mock_incubator_state`].
pub fn mock_incubator() -> DeviceManifest {
    let mut channel_limits = BTreeMap::new();
    channel_limits.insert("chamber.setpoint".to_string(), (5.0, 50.0)); // 5–50 °C
    channel_limits.insert("chamber.co2_setpoint".to_string(), (0.0, 20.0)); // 0–20% CO2
    channel_limits.insert("chamber.humidity_setpoint".to_string(), (60.0, 100.0)); // 60–100% RH
    let mut max_write_rate_hz = BTreeMap::new();
    max_write_rate_hz.insert("chamber.setpoint".to_string(), 1.0); // 1 Hz; the gas mass is large
    DeviceManifest {
        device_id: "mock-incubator-01".into(),
        model: "MockIncubator I1 (Heracell-class)".into(),
        firmware: "0.1.0-mock".into(),
        tags: vec![
            "37 °C, 5% CO2, 95% humidity — the mammalian cell-culture standard. Drift > 1 °C during a 24h experiment compromises the data.".into(),
            "Door lock is destructive: unlatching mid-experiment collapses the gas environment in ~30 s. Always FORGET (abort) before physical access.".into(),
            "CO2 is supplied from a tank; a low tank is observable as drift in chamber.co2 toward room air (~0.04%).".into(),
        ],
        readable: vec![
            Channel { name: "chamber.temperature".into(), unit: Some("degC".into()), writable: false, range: Some((5.0, 50.0)), destructive: false, ..Default::default() },
            Channel { name: "chamber.co2".into(), unit: Some("pct".into()), writable: false, range: Some((0.0, 20.0)), destructive: false, ..Default::default() },
            Channel { name: "chamber.humidity".into(), unit: Some("pct".into()), writable: false, range: Some((0.0, 100.0)), destructive: false, ..Default::default() },
        ],
        writable: vec![
            Channel { name: "chamber.setpoint".into(), unit: Some("degC".into()), writable: true, range: Some((5.0, 50.0)), destructive: false, ..Default::default() },
            Channel { name: "chamber.co2_setpoint".into(), unit: Some("pct".into()), writable: true, range: Some((0.0, 20.0)), destructive: false, ..Default::default() },
            Channel { name: "chamber.humidity_setpoint".into(), unit: Some("pct".into()), writable: true, range: Some((60.0, 100.0)), destructive: false, ..Default::default() },
            Channel { name: "door.lock".into(), unit: Some("bool".into()), writable: true, range: Some((0.0, 1.0)), destructive: true, ..Default::default() },
        ],
        safety: SafetyEnvelope { channel_limits, max_write_rate_hz, destructive_requires_grant: true, abort_supported: true },
        transport: "mock".into(),
    }
}

/// Initial state for the microscope: stage and focus at their zero
/// positions with the targets agreeing, camera at 10 ms exposure and gain
/// 1. Pairs with [`mock_microscope`].
pub fn mock_microscope_state() -> BTreeMap<String, MhsValue> {
    [
        ("stage.x", 0.0),
        ("stage.y", 0.0),
        ("stage.x_target", 0.0),
        ("stage.y_target", 0.0),
        ("objective.z", 0.0),
        ("objective.z_target", 0.0),
        ("camera.exposure_ms", 10.0),
        ("camera.gain", 1.0),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), MhsValue::Float(v)))
    .collect()
}

/// Inverted microscope XY stage + Z focus + camera. Modeled on the
/// Nikon Ti2-E + Hamamatsu ORCA-Flash4 line (MBF Bioscience ScanImage
/// is the partner software, F16). Read = position; write = move target.
/// 3-axis stage; exposure & gain are camera-side. No destructive channels
/// — a misplaced move is recoverable, just slow.
///
/// The envelope: stage targets limited to the slide travel (±100 mm x,
/// ±75 mm y) at 50 commands per second, focus to ±2 mm, exposure to
/// 0.1..5000 ms and gain to 1..100. Each axis relaxes toward its target
/// (50 ms for the stage, 20 ms for focus). Initial state:
/// [`mock_microscope_state`].
pub fn mock_microscope() -> DeviceManifest {
    let mut channel_limits = BTreeMap::new();
    // Standard slide is 75×25 mm; stage travel usually a bit larger.
    channel_limits.insert("stage.x_target".to_string(), (-100.0, 100.0)); // mm
    channel_limits.insert("stage.y_target".to_string(), (-75.0, 75.0));
    channel_limits.insert("objective.z_target".to_string(), (-2.0, 2.0)); // mm; small Z
    channel_limits.insert("camera.exposure_ms".to_string(), (0.1, 5000.0));
    channel_limits.insert("camera.gain".to_string(), (1.0, 100.0));
    let mut max_write_rate_hz = BTreeMap::new();
    max_write_rate_hz.insert("stage.x_target".to_string(), 50.0); // 50 Hz; stages are fast
    max_write_rate_hz.insert("stage.y_target".to_string(), 50.0);
    DeviceManifest {
        device_id: "mock-microscope-01".into(),
        model: "MockMicroscope M1 (Ti2-E-class)".into(),
        firmware: "0.1.0-mock".into(),
        tags: vec![
            "Inverted microscope; 75×25 mm slide; objectives are changed manually (not in scope of MHS). Camera = sCMOS, 16-bit.".into(),
            "Autofocus is the agent's job: write objective.z_target in 0.5 µm steps and read camera intensity until peak.".into(),
            "Stage moves are NOT destructive; a misplaced target is just slow. Camera gain > 50 saturates in low-light; keep ≤ 30 for live imaging.".into(),
        ],
        readable: vec![
            Channel { name: "stage.x".into(), unit: Some("mm".into()), writable: false, range: Some((-100.0, 100.0)), destructive: false, ..Default::default() },
            Channel { name: "stage.y".into(), unit: Some("mm".into()), writable: false, range: Some((-75.0, 75.0)), destructive: false, ..Default::default() },
            Channel { name: "objective.z".into(), unit: Some("mm".into()), writable: false, range: Some((-2.0, 2.0)), destructive: false, ..Default::default() },
            Channel { name: "camera.intensity".into(), unit: Some("counts".into()), writable: false, range: Some((0.0, 65535.0)), destructive: false, ..Default::default() },
        ],
        writable: vec![
            Channel { name: "stage.x_target".into(), unit: Some("mm".into()), writable: true, range: Some((-100.0, 100.0)), destructive: false, ..Default::default() },
            Channel { name: "stage.y_target".into(), unit: Some("mm".into()), writable: true, range: Some((-75.0, 75.0)), destructive: false, ..Default::default() },
            Channel { name: "objective.z_target".into(), unit: Some("mm".into()), writable: true, range: Some((-2.0, 2.0)), destructive: false, ..Default::default() },
            Channel { name: "camera.exposure_ms".into(), unit: Some("ms".into()), writable: true, range: Some((0.1, 5000.0)), destructive: false, ..Default::default() },
            Channel { name: "camera.gain".into(), unit: Some("frac".into()), writable: true, range: Some((1.0, 100.0)), destructive: false, ..Default::default() },
        ],
        safety: SafetyEnvelope { channel_limits, max_write_rate_hz, destructive_requires_grant: true, abort_supported: true },
        transport: "mock".into(),
    }
}

/// Initial state for the 96-well plate handler: arm at the origin with no
/// plate held (`plate.holder` = 0: 0 = empty, 1 = source, 2 = destination)
/// and the pipette empty. Pairs with [`mock_plate_handler`].
pub fn mock_plate_handler_state() -> BTreeMap<String, MhsValue> {
    [
        ("arm.x", 0.0),
        ("arm.y", 0.0),
        ("arm.z", 0.0),
        ("arm.x_target", 0.0),
        ("arm.y_target", 0.0),
        ("arm.z_target", 0.0),
        ("pipette.volume_ul", 0.0),
        ("pipette.volume_ul_target", 0.0),
        ("plate.holder", 0.0), // 0 = empty, 1 = source plate, 2 = dest plate
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), MhsValue::Float(v)))
    .collect()
}

/// 96-well plate handler — the high-throughput screening canonical.
/// Modeled on the Tecan Fluent / Hamilton STAR line (Tecan + Hamilton
/// are partner vendors, F16). XYZ arm + pipette; plate.holder switches
/// between source and destination. Pipette volume > 200 µL is destructive
/// (well overflow).
///
/// The envelope: arm targets limited to the travel envelope (300 × 200 ×
/// 100 mm), x at 100 commands per second; pipette volume 0..200 µL and
/// destructive beyond anything the agent should command without a grant
/// (a standard 96-well overflows near 200 µL); `plate.holder` 0..2 and
/// destructive (switching mid-protocol). The plunger relaxes toward its
/// target with a 0.5 s time constant. Initial state:
/// [`mock_plate_handler_state`].
pub fn mock_plate_handler() -> DeviceManifest {
    let mut channel_limits = BTreeMap::new();
    channel_limits.insert("arm.x_target".to_string(), (0.0, 300.0)); // mm
    channel_limits.insert("arm.y_target".to_string(), (0.0, 200.0));
    channel_limits.insert("arm.z_target".to_string(), (0.0, 100.0));
    channel_limits.insert("pipette.volume_ul_target".to_string(), (0.0, 200.0)); // 0-200 µL
    let mut max_write_rate_hz = BTreeMap::new();
    max_write_rate_hz.insert("arm.x_target".to_string(), 100.0); // stages are fast
    DeviceManifest {
        device_id: "mock-plate-handler-01".into(),
        model: "MockPlateHandler P1 (Tecan-Fluent-class)".into(),
        firmware: "0.1.0-mock".into(),
        tags: vec![
            "96-well plate; 9 mm well spacing; SBS standard footprint 127.76 × 85.48 mm.".into(),
            "Pipette volume > 200 µL overflows a standard 96-well (max working volume ~200 µL). Treat as destructive.".into(),
            "Plate.holder 0=empty, 1=source, 2=destination. Switching mid-protocol is destructive; abort first.".into(),
        ],
        readable: vec![
            Channel { name: "arm.x".into(), unit: Some("mm".into()), writable: false, range: Some((0.0, 300.0)), destructive: false, ..Default::default() },
            Channel { name: "arm.y".into(), unit: Some("mm".into()), writable: false, range: Some((0.0, 200.0)), destructive: false, ..Default::default() },
            Channel { name: "arm.z".into(), unit: Some("mm".into()), writable: false, range: Some((0.0, 100.0)), destructive: false, ..Default::default() },
            Channel { name: "pipette.volume_ul".into(), unit: Some("uL".into()), writable: false, range: Some((0.0, 200.0)), destructive: false, ..Default::default() },
            Channel { name: "plate.holder".into(), unit: Some("enum".into()), writable: false, range: Some((0.0, 2.0)), destructive: true, ..Default::default() },
        ],
        writable: vec![
            Channel { name: "arm.x_target".into(), unit: Some("mm".into()), writable: true, range: Some((0.0, 300.0)), destructive: false, ..Default::default() },
            Channel { name: "arm.y_target".into(), unit: Some("mm".into()), writable: true, range: Some((0.0, 200.0)), destructive: false, ..Default::default() },
            Channel { name: "arm.z_target".into(), unit: Some("mm".into()), writable: true, range: Some((0.0, 100.0)), destructive: false, ..Default::default() },
            Channel { name: "pipette.volume_ul_target".into(), unit: Some("uL".into()), writable: true, range: Some((0.0, 200.0)), destructive: true, ..Default::default() },
            Channel { name: "plate.holder".into(), unit: Some("enum".into()), writable: true, range: Some((0.0, 2.0)), destructive: true, ..Default::default() },
        ],
        safety: SafetyEnvelope { channel_limits, max_write_rate_hz, destructive_requires_grant: true, abort_supported: true },
        transport: "mock".into(),
    }
}

// ──────────────────────────────────────────────────────────────────────
// QuEra-style Rydberg laser lock. The press's only quantitative case
// (F12): an agent-built controller recovers the laser lock 99.3% of the
// time without human intervention.
// ──────────────────────────────────────────────────────────────────────

/// Initial state for the QuEra-style Rydberg laser: unlocked and quiet —
/// `lock.state` 0 (0 = unlocked, 1 = locking, 2 = locked), no lock error,
/// piezo at 75 V with its target agreeing, laser current at 0 mA with a
/// 250 mA target. Pairs with [`mock_laser`].
pub fn mock_laser_state() -> BTreeMap<String, MhsValue> {
    [
        ("lock.error_hz", 0.0),
        ("lock.state", 0.0), // 0=unlocked, 1=locking, 2=locked
        ("piezo.voltage", 75.0),
        ("piezo.target", 75.0),
        ("current.ma", 0.0),
        ("current.ma_target", 250.0),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), MhsValue::Float(v)))
    .collect()
}

/// QuEra-style 689 nm Rydberg reference-cavity laser (MHS-built, F12).
/// `lock.state` is an enum (0=unlocked, 1=locking, 2=locked) encoded as
/// a float for the MhsValue::Float surface. The 99.3% relock rate in F12
/// is the press's only quantitative case; the controller's job is to
/// detect unlocked and shed load, not to relock.
///
/// The envelope: `piezo.target` 0..150 V at up to 200 commands per second
/// (the piezo is fast), `current.ma_target` 0..500 mA. Nothing here is
/// destructive, so the laser declares no grant requirement. `lock.state`
/// and `lock.error_hz` are readable only — an agent can watch the lock but
/// not set it; a lock that breaks is physics, which is what
/// [`MockMHS::disturb`] is for. `piezo.voltage` relaxes toward
/// `piezo.target` with a 20 ms time constant. Initial state:
/// [`mock_laser_state`].
pub fn mock_laser() -> DeviceManifest {
    let mut channel_limits = BTreeMap::new();
    channel_limits.insert("piezo.target".to_string(), (0.0, 150.0));
    channel_limits.insert("current.ma_target".to_string(), (0.0, 500.0));
    let mut max_write_rate_hz = BTreeMap::new();
    max_write_rate_hz.insert("piezo.target".to_string(), 200.0); // piezo is fast
    DeviceManifest {
        device_id: "mock-laser-01".into(),
        model: "MockLaser L1 (QuEra-class)".into(),
        firmware: "0.1.0-mock".into(),
        tags: vec![
            "689 nm Rydberg reference cavity; Rb-87 D2 line; lock holds ±200 kHz cold.".into(),
            "Mechanical disturbance >0.3 g breaks lock for ~6 s; agent must shed load during recovery.".into(),
            "100% current at 25°C ambient → 2 W intracavity — no eyewear in beam path.".into(),
            "Press cites 99.3% autonomous relock at QuEra (F12). Controller's job: detect & shed, not relock.".into(),
        ],
        readable: vec![
            Channel { name: "lock.error_hz".into(), unit: Some("Hz".into()), writable: false, range: Some((-500.0, 500.0)), destructive: false, ..Default::default() },
            Channel { name: "lock.state".into(), unit: Some("enum".into()), writable: false, range: Some((0.0, 2.0)), destructive: false, ..Default::default() },
            Channel { name: "piezo.voltage".into(), unit: Some("V".into()), writable: false, range: Some((0.0, 150.0)), destructive: false, ..Default::default() },
        ],
        writable: vec![
            Channel { name: "piezo.target".into(), unit: Some("V".into()), writable: true, range: Some((0.0, 150.0)), destructive: false, ..Default::default() },
            Channel { name: "current.ma_target".into(), unit: Some("mA".into()), writable: true, range: Some((0.0, 500.0)), destructive: false, ..Default::default() },
        ],
        safety: SafetyEnvelope { channel_limits, max_write_rate_hz, destructive_requires_grant: false, abort_supported: true },
        transport: "mock".into(),
    }
}
