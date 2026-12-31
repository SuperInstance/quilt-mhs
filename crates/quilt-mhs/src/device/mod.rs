//! The quilt-as-MHS-device adapter (substrate side): expose a quilt
//! runtime as an MHS-addressable machine. Cells/sheets become the
//! addressable resources; other agents — Claude, other fleets, other
//! quilt runtimes — operate the substrate through the same MHS-shaped
//! surface defined in `mhs::types`.
//!
//! Two deployment modes fall out for free:
//!
//! - **Intra-quilt**: cells in one sheet drive cells in another sheet
//!   through MHS-shaped messages instead of direct LINKs — useful when the
//!   sheets live in different processes and you want the safety envelope
//!   enforced at the seam.
//! - **Inter-quilt**: two quilt runtimes federation-test each other; see
//!   `federation`.
//!
//! The sheet here is a deliberately small reference runtime. A real
//! deployment swaps `SheetRuntime` for quilt-rust's `QuiltEngine` (same
//! opcode vocabulary, `Arc<QuiltEngine>` at the boundary) — the profile
//! only needs `define/set/get/tick`, which is exactly what the engine's
//! public API already offers.

pub mod federation;
use crate::mhs::client::MhsClient;
use crate::mhs::types::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Cell kinds exposed by the device (the quilt-rust vocabulary).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SheetCellKind {
    /// Static value: readable.
    Value,
    /// Reactive expression: readable.
    Formula,
    /// Polled input: readable (telemetry source).
    Sensor,
    /// Physical port: readable AND writable within contract.
    Io,
}

/// One cell of a [`SheetRuntime`]: the unit the substrate exposes as an MHS
/// channel. The cell's `kind` decides whether it is readable-only or
/// writable; its `range` and `destructive` flag become the enforced
/// envelope.
#[derive(Debug, Clone)]
pub struct SheetCell {
    /// Which quilt kind of cell this is (value / formula / sensor / IO).
    /// Only [`SheetCellKind::Io`] cells are writable through the MHS
    /// surface.
    pub kind: SheetCellKind,
    /// The cell's current value. Also the source of the channel's
    /// [`ChannelKind`]: the manifest infers the kind from this value, and
    /// writes are checked against that same inference.
    pub value: MhsValue,
    /// Contract range for numeric cells — becomes the enforced channel
    /// limit in the safety envelope. `None` means "no declared range".
    pub range: Option<(f64, f64)>,
    /// Destructive writes need an interlock grant (the forking rule).
    pub destructive: bool,
    /// The value an abort leaves this cell at, for cells whose value has
    /// no numeric contract to park at (Bool, Str). None means "the contract
    /// range parks it" for a numeric cell, and "nowhere safe is declared"
    /// for the rest — which makes a writable cell of that kind an invalid
    /// manifest (ManifestError::UnparkableWritable): an estop must not
    /// guess whether a boolean parks on or off.
    pub park: Option<MhsValue>,
}

/// A minimal reference quilt sheet. The device side of the bridge only
/// needs this surface; quilt-rust's `QuiltEngine` is a drop-in.
///
/// The sheet is the operator-side handle on the substrate's state: `set`
/// enforces only the cell's contract range and does not check value kinds
/// or interlocks. Those checks live at the MHS seam
/// ([`QuiltDeviceProfile::write`]), where untrusted agents reach the sheet.
#[derive(Debug, Clone, Default)]
pub struct SheetRuntime {
    /// Every cell, keyed by name. Iteration order is name order, so the
    /// manifest built from it is deterministic.
    pub cells: BTreeMap<String, SheetCell>,
    /// The sheet's own clock in seconds; advances only through
    /// [`SheetRuntime::tick`].
    pub clock: f64,
}

impl SheetRuntime {
    /// An empty sheet at `t = 0`.
    pub fn new() -> Self {
        SheetRuntime::default()
    }

    /// Define (or redefine) a cell. Redefining an existing name replaces
    /// the cell wholesale; there is no merge.
    pub fn define(
        &mut self,
        name: &str,
        kind: SheetCellKind,
        value: MhsValue,
        range: Option<(f64, f64)>,
        destructive: bool,
    ) {
        self.cells.insert(
            name.to_string(),
            SheetCell {
                kind,
                value,
                range,
                destructive,
                park: None,
            },
        );
    }

    /// Declare the value an abort leaves a cell at.
    ///
    /// This is the operator-side half of A-9, for the cells a contract
    /// range cannot answer: a boolean or a text cell has no numeric floor
    /// to fall back to, and the safe end — a scram parks engaged, an enable
    /// parks off — is a fact about the machine, not a library default.
    /// Refused with MhsError::Unknown for an unknown cell and
    /// MhsError::BadValue for a value the cell's own kind would not accept,
    /// because a park value no command could ever write there is a hazard
    /// rather than a safe state.
    pub fn declare_park(&mut self, name: &str, value: MhsValue) -> MhsResult<()> {
        let c = self
            .cells
            .get_mut(name)
            .ok_or_else(|| MhsError::Unknown(name.to_string()))?;
        let kind = ChannelKind::of(&c.value);
        if !kind.accepts(&value) {
            return Err(MhsError::BadValue(format!(
                "'{name}' is a {kind:?} cell; it cannot park at {value:?}"
            )));
        }
        c.park = Some(value);
        Ok(())
    }

    /// The current value of a cell, or `None` if no cell has that name.
    pub fn get(&self, name: &str) -> Option<&MhsValue> {
        self.cells.get(name).map(|c| &c.value)
    }

    /// Set a cell's value, enforcing only its contract `range`.
    ///
    /// This is the sheet's own (operator-side) setter, not the MHS seam: it
    /// does **not** check the value's kind, finiteness, or any interlock
    /// grant, and the range check applies only when the value is numeric.
    /// Agents reach a sheet through [`QuiltDeviceProfile::write`], which
    /// performs those checks before calling this. Returns
    /// [`MhsError::Unknown`] for an unknown cell and
    /// [`MhsError::SafetyViolation`] for a numeric value outside the
    /// range; a rejected set leaves the value unchanged.
    pub fn set(&mut self, name: &str, value: MhsValue) -> MhsResult<()> {
        let c = self
            .cells
            .get_mut(name)
            .ok_or_else(|| MhsError::Unknown(name.to_string()))?;
        if let Some((lo, hi)) = c.range {
            if !crate::mhs::types::interval_contains(&value, lo, hi) {
                return Err(MhsError::SafetyViolation(
                    name.to_string(),
                    format!("{value:?} outside contract {lo}..{hi}"),
                ));
            }
        }
        c.value = value;
        Ok(())
    }

    /// The sheet's own TICK: monotonic, drains nothing by itself (a real
    /// engine drains queued effects here). `dt` must be finite and
    /// strictly positive; anything else (zero, negative, NaN, infinity) is
    /// [`MhsError::NotMonotonic`] and leaves the clock untouched. Returns
    /// the new clock value.
    pub fn tick(&mut self, dt: f64) -> MhsResult<f64> {
        let next = self.clock + dt;
        if !(dt.is_finite() && dt > 0.0 && next.is_finite()) {
            return Err(MhsError::NotMonotonic);
        }
        self.clock = next;
        Ok(self.clock)
    }
}

/// A quilt runtime exposed AS an MHS device. Implements [`MhsClient`]
/// over itself (in-process transport): the same trait the controller side
/// consumes, so an adapter can drive a device profile with zero extra
/// plumbing — that IS the intra-quilt loop.
///
/// Every write through the [`MhsClient`] impl is checked by the profile
/// before it touches the sheet: latched → channel exists and is an IO
/// cell → value is finite and of the channel's [`ChannelKind`] → contract
/// range → interlock grant (destructive cells only; the envelope is
/// checked before the interlock, A-12). A rejected write leaves the
/// sheet unchanged.
pub struct QuiltDeviceProfile {
    /// The device id this profile answers to; `discover` returns exactly
    /// this one id and every other method refuses a different one.
    pub device_id: DeviceId,
    /// Free-form model string carried into the manifest.
    pub model: String,
    /// The quilt sheet behind the device: cells are the channels. Public so
    /// an operator can define cells and read state directly; the envelope
    /// is enforced only on the [`MhsClient`] methods.
    pub sheet: SheetRuntime,
    grants: BTreeSet<String>,
    aborted: Option<String>,
    /// Human/operator notes carried into the manifest `tags` (the MHS
    /// natural-language knowledge channel).
    pub tags: Vec<String>,
}

// Compact summary: identity, size, latch and grant state. Cell values are
// deliberately omitted — print `sheet` if you need them.
impl std::fmt::Debug for QuiltDeviceProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuiltDeviceProfile")
            .field("device_id", &self.device_id)
            .field("model", &self.model)
            .field("cells", &self.sheet.cells.len())
            .field("aborted", &self.aborted.is_some())
            .field("grants", &self.grants.len())
            .finish()
    }
}

impl QuiltDeviceProfile {
    /// A ready-made demo substrate: a small boat-controller sheet —
    /// bilge sensor, pump IO, engine throttle, a destructive `engine.scram`
    /// (a [`ChannelKind::Bool`] channel) and a log cell. It passes
    /// `mhs::conformance` (`tests/conformance.rs`).
    pub fn demo(device_id: &str) -> Self {
        let mut sheet = SheetRuntime::new();
        sheet.define(
            "bilge.depth",
            SheetCellKind::Sensor,
            MhsValue::Float(0.12),
            Some((0.0, 2.0)),
            false,
        );
        sheet.define(
            "pump.duty",
            SheetCellKind::Io,
            MhsValue::Float(0.0),
            Some((0.0, 100.0)),
            false,
        );
        sheet.define(
            "engine.throttle",
            SheetCellKind::Io,
            MhsValue::Float(0.0),
            Some((0.0, 100.0)),
            false,
        );
        sheet.define(
            "engine.scram",
            SheetCellKind::Io,
            MhsValue::Bool(false),
            None,
            true,
        );
        // A scram is the case an estop must not guess about: the safe end
        // of this boolean is ENGAGED, so an abort parks it true. An enable
        // would declare the other way; the library never picks for you.
        sheet
            .declare_park("engine.scram", MhsValue::Bool(true))
            .expect("the demo sheet declares its scram");
        sheet.define(
            "log.line",
            SheetCellKind::Formula,
            MhsValue::Str("boot".into()),
            None,
            false,
        );
        QuiltDeviceProfile {
            device_id: device_id.to_string(),
            model: "QuiltSheet 0.1".into(),
            sheet,
            grants: BTreeSet::new(),
            aborted: None,
            tags: vec![
                "This substrate is a live quilt sheet; every channel is a cell. VIEW cells with SENSOR kind, EFFECT cells with IO kind.".into(),
                "engine.scram is destructive: it kills the engine and needs an interlock grant to command.".into(),
            ],
        }
    }

    /// Wrap a sheet as an MHS device. The profile starts unlatched with no
    /// grants held. In debug builds the sheet's manifest is validated —
    /// a sheet whose IO cells would publish an envelope `validate()` rejects
    /// (an unbounded numeric actuator, a range on a text cell) panics here
    /// instead of going live.
    pub fn new(device_id: &str, model: &str, sheet: SheetRuntime, tags: Vec<String>) -> Self {
        let profile = QuiltDeviceProfile {
            device_id: device_id.to_string(),
            model: model.to_string(),
            sheet,
            grants: BTreeSet::new(),
            aborted: None,
            tags,
        };
        debug_assert!(
            profile.build_manifest().validate().is_ok(),
            "sheet publishes an invalid manifest"
        );
        profile
    }

    /// Build the MHS manifest ("reference file") for this sheet: sensor
    /// and formula cells are readable; IO cells are readable and writable
    /// within their contracts; contracts + destructive flags become the
    /// enforced safety envelope.
    ///
    /// Each channel's [`ChannelKind`] is inferred from the cell's *current*
    /// value with [`ChannelKind::of`] — a cell holding a number is a
    /// `Number` channel, a `Bool` is a `Bool` channel, a `Str` is a `Text`
    /// channel, and `Null` reads as `Number` (nothing to infer from). The
    /// profile never infers `Enum`; a channel of that kind has to be
    /// described by a hand-built manifest. Because [`Self::write`] refuses
    /// values of any other kind, a cell's kind cannot drift through the
    /// MHS surface (an operator changing the sheet directly can of course
    /// change it). The manifest is rebuilt on every call, so it always
    /// describes the sheet as it is now. No write-rate limits are declared
    /// (`max_write_rate_hz` is empty).
    pub fn build_manifest(&self) -> DeviceManifest {
        let mut readable = Vec::new();
        let mut writable = Vec::new();
        let mut limits = BTreeMap::new();
        for (name, c) in &self.sheet.cells {
            let channel = Channel {
                name: name.clone(),
                unit: None,
                writable: c.kind == SheetCellKind::Io,
                range: c.range,
                destructive: c.destructive,
                kind: ChannelKind::of(&c.value),
                park: c.park.clone(),
            };
            if let Some(range) = c.range {
                limits.insert(name.clone(), range);
            }
            match c.kind {
                SheetCellKind::Io => {
                    readable.push(channel.clone());
                    writable.push(channel);
                }
                _ => readable.push(channel),
            }
        }
        DeviceManifest {
            device_id: self.device_id.clone(),
            model: self.model.clone(),
            firmware: "quilt-sheet-0.1".into(),
            tags: self.tags.clone(),
            readable,
            writable,
            safety: SafetyEnvelope {
                channel_limits: limits,
                max_write_rate_hz: BTreeMap::new(),
                destructive_requires_grant: true,
                abort_supported: true,
            },
            transport: "quilt-sheet-inprocess".into(),
        }
    }

    fn ensure_not_aborted(&self) -> MhsResult<()> {
        match &self.aborted {
            Some(r) => Err(MhsError::Aborted(r.clone())),
            None => Ok(()),
        }
    }

    /// Operator-side unlatch (agents do not clear their own aborts). After
    /// an abort the cell values stay parked and no grants are held —
    /// [`MhsClient::abort`] drops them — so a cleared profile is writable
    /// again, but destructive cells need a fresh grant.
    pub fn clear_abort(&mut self) {
        self.aborted = None;
        self.grants.clear();
    }
}

impl MhsClient for QuiltDeviceProfile {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        Ok(vec![self.device_id.clone()])
    }

    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        if device != &self.device_id {
            return Err(MhsError::Unknown(device.clone()));
        }
        Ok(self.build_manifest())
    }

    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        if device != &self.device_id {
            return Err(MhsError::Unknown(device.clone()));
        }
        let v = self
            .sheet
            .get(channel)
            .cloned()
            .ok_or_else(|| MhsError::Unknown(format!("{device}:{channel}")))?;
        Ok(Sample {
            device: device.clone(),
            channel: channel.to_string(),
            value: v,
            t: self.sheet.clock,
        })
    }

    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        if device != &self.device_id {
            return Err(MhsError::Unknown(device.clone()));
        }
        self.ensure_not_aborted()?;
        let cell = self
            .sheet
            .cells
            .get(channel)
            .ok_or_else(|| MhsError::Unknown(format!("{device}:{channel}")))?;
        if cell.kind != SheetCellKind::Io {
            return Err(MhsError::BadValue(format!("{channel} is not an IO cell")));
        }
        // Value sanity — same step and same order as `SimDevice::enforce`:
        // a non-finite number is never a value, and a value of the wrong
        // shape for the channel is refused before anyone is sent to fetch a
        // grant. The kind is inferred from the cell's current value exactly
        // as `build_manifest` does, so the published manifest and this check
        // cannot disagree. `SheetRuntime::set` alone is not enough: it only
        // range-checks numeric values, so `Str("fast")` on `pump.duty` used
        // to be accepted and stored.
        if let MhsValue::Float(v) = &value {
            if !v.is_finite() {
                return Err(MhsError::BadValue(format!(
                    "{device}:{channel}: NaN and infinities are never values"
                )));
            }
        }
        let kind = ChannelKind::of(&cell.value);
        if !kind.accepts(&value) {
            return Err(MhsError::BadValue(format!(
                "{device}:{channel}: channel is {kind:?}, got {value:?}"
            )));
        }
        // Envelope before interlock (same order as the mock): an
        // out-of-contract value is refused no matter who is asking, so an
        // agent is never sent to fetch a grant for a write that would be
        // rejected anyway. `SheetRuntime::set` checks the contract again
        // when it applies the write.
        if let Some((lo, hi)) = cell.range {
            if !crate::mhs::types::interval_contains(&value, lo, hi) {
                return Err(MhsError::SafetyViolation(
                    format!("{device}:{channel}"),
                    format!("value {value:?} outside contract {lo}..{hi}"),
                ));
            }
        }
        if cell.destructive && !self.grants.contains(channel) {
            return Err(MhsError::GrantRequired(format!(
                "{device}:{channel} is destructive"
            )));
        }
        self.sheet.set(channel, value.clone())?;
        Ok(Sample {
            device: device.clone(),
            channel: channel.to_string(),
            value,
            t: self.sheet.clock,
        })
    }

    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        let mut done = 0;
        for s in steps {
            if s.device != self.device_id {
                // All-or-abort (A-5): a step for another device is a
                // rejected step — the sheet latches, exactly as it does for
                // any other rejection, so no earlier step stays applied
                // on an unlatched sheet.
                let reason = format!("foreign device {}", s.device);
                let own = self.device_id.clone();
                let _ = self.abort(&own, &reason);
                return Ok(ProgramReceipt {
                    accepted_steps: done,
                    completed: false,
                    abort_reason: Some(reason),
                });
            }
            match self.write(&s.device, &s.channel, s.value) {
                Ok(_) => done += 1,
                Err(e) => {
                    // All-or-abort (A-5): a rejected step latches the sheet,
                    // exactly as the mock and the federation link do.
                    let _ = self.abort(&s.device, "program step rejected");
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
        if device != &self.device_id {
            return Err(MhsError::Unknown(device.clone()));
        }
        if reason.trim().is_empty() {
            return Err(MhsError::BadValue(
                "an abort must say why: the reason is what the operator reads".into(),
            ));
        }
        // First-out: the reason that latched the sheet is the one an
        // operator needs; a later abort reports the latch as it stands.
        if let Some(first) = &self.aborted {
            return Ok(AbortReceipt {
                device: device.clone(),
                reason: first.clone(),
                latched: true,
            });
        }
        self.aborted = Some(reason.to_string());
        // FORGET-shaped teardown: park every IO cell at its contract floor.
        let names: Vec<String> = self
            .sheet
            .cells
            .iter()
            .filter(|(_, c)| c.kind == SheetCellKind::Io)
            .map(|(n, _)| n.clone())
            .collect();
        for n in names {
            // Park value (A-9) through the one rule, Channel::park_as_value:
            // the cell's declared park where it has one (a scram parks
            // engaged; an enable parks off — see SheetRuntime::declare_park),
            // otherwise zero when the contract contains zero and the
            // contract floor otherwise. A cell with neither has nothing
            // safe to go to and is left as it is.
            if let Some(cell) = self.sheet.cells.get(&n) {
                let channel = Channel {
                    name: n.clone(),
                    unit: None,
                    writable: true,
                    range: cell.range,
                    destructive: cell.destructive,
                    kind: ChannelKind::of(&cell.value),
                    park: cell.park.clone(),
                };
                if let Some(park) = channel.park_as_value() {
                    self.sheet.set(&n, park).ok();
                }
            }
        }
        self.grants.clear();
        Ok(AbortReceipt {
            device: device.clone(),
            reason: reason.to_string(),
            latched: true,
        })
    }

    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        if device != &self.device_id {
            return Err(MhsError::Unknown(device.clone()));
        }
        // A grant cannot be taken "through" a latch (A-13).
        self.ensure_not_aborted()?;
        self.grants.insert(channel.to_string());
        Ok(())
    }

    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        if device != &self.device_id {
            return Err(MhsError::Unknown(device.clone()));
        }
        self.grants.remove(channel);
        Ok(())
    }

    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        self.sheet.tick(dt)
    }
}
