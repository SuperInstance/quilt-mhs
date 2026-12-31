//! The quilt→MHS adapter (controller side): quilt cells and effects drive
//! MHS devices. The 5+1 quilt opcodes map onto the announced MHS surface
//! like this (sources + assumptions in MHS-SPEC-WATCH.md):
//!
//! | quilt opcode | MHS surface | why |
//! |---|---|---|
//! | `BIND(name, value)` | cell ↔ device-channel registration (`manifest` lookup) | a bound cell IS an addressable resource |
//! | `LINK(a, b)` | cell-to-device graph edge | links carry propagation to device-bound tails |
//! | `EFFECT(target, v)` | `write(device, channel, v)` | "write" is the announced primitive |
//! | `VIEW(target)` | `read(device, channel)` | "read" is the announced primitive |
//! | `TICK(dt)` | `poll(dt)` — the machine's control-loop step | devices run loops; TICK drains them |
//! | `FORGET(x)` | `abort(device)` + grant release | safety teardown; interlocks are first-class forgettable state |
//!
//! The 5+1+1 laws are enforced here (see `tests/laws.rs`):
//! BIND idempotence, LINK transitivity, EFFECT associativity, VIEW purity,
//! TICK monotonicity, super-relevance (hand-ranked channels), and
//! FORGET-completeness (teardown leaves no trace the laws can see).

use crate::mhs::client::MhsClient;
use crate::mhs::types::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// A hand (curator) that a cell serves — super-relevance counts how many
/// distinct hands a device channel satisfies.
pub type HandId = String;

/// Where a cell's EFFECT/VIEW actually lands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceBinding {
    /// The device the channel lives on (its `device_id`).
    pub device: DeviceId,
    /// The channel on that device; every EFFECT on the bound cell becomes
    /// a write here, every VIEW a read.
    pub channel: String,
    /// True when the channel is writable (EFFECT-capable). Readable-only
    /// bindings are VIEW cells (sensors).
    pub effect_capable: bool,
    /// True when the device declares the channel destructive: an EFFECT
    /// on the bound cell is refused until a grant is held
    /// ([`QuiltMhsAdapter::grant`]). Always false for read-only bindings.
    pub destructive: bool,
}

/// The adapter's record for one quilt cell: its value, its outbound links,
/// the device channel it is bound to (if any), and the hands it serves.
/// Private to the adapter's bookkeeping; the laws in `tests/laws.rs`
/// observe it only through [`QuiltMhsAdapter`]'s methods and journal.
#[derive(Debug, Clone)]
pub struct Cell {
    /// The cell's current value. For device-bound cells this is the last
    /// value read or written, not a live reading.
    pub value: MhsValue,
    /// outbound links a → b
    pub links: BTreeSet<String>,
    /// The device channel this cell addresses, or `None` for a local cell.
    pub binding: Option<DeviceBinding>,
    /// Hands (curators) this cell serves; counted by super-relevance.
    pub hands: BTreeSet<HandId>,
}

/// One adapter-side opcode event (append-only journal; TICK_monotonicity
/// and forget-completeness are observable from outside through it).
///
/// The events are the adapter's *intent and outcome* record: a `Bind` is
/// journaled only when it changed something (the second identical BIND
/// journals nothing), an `EffectDevice` only when the device accepted the
/// write, a `ReleaseGrant` only when a holder really let go.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OpEvent {
    /// A local cell was bound to a value.
    Bind {
        /// The cell's name.
        name: String,
        /// The value it was bound to.
        value: MhsValue,
    },
    /// A cell was bound to a device channel.
    BindDevice {
        /// The cell's name.
        name: String,
        /// The device the channel lives on.
        device: DeviceId,
        /// The channel the cell now addresses.
        channel: String,
    },
    /// A link was added from one cell to another.
    Link {
        /// The source cell.
        from: String,
        /// The target cell.
        to: String,
    },
    /// EFFECT was requested on a cell (journaled after every propagated
    /// write landed; a rejected EFFECT journals no `Effect`).
    Effect {
        /// The cell the EFFECT was issued on.
        name: String,
        /// The value it was asked to take.
        value: MhsValue,
    },
    /// An EFFECT reached a device channel and the device accepted it.
    EffectDevice {
        /// The bound cell whose EFFECT caused the write.
        name: String,
        /// The device written to.
        device: DeviceId,
        /// The channel written to.
        channel: String,
        /// The value the device accepted.
        value: MhsValue,
    },
    /// VIEW was taken on a cell.
    View {
        /// The cell viewed.
        name: String,
    },
    /// TICK advanced the clock.
    Tick {
        /// The step size in seconds.
        dt: f64,
        /// The adapter clock after the step.
        t: f64,
    },
    /// An interlock grant was taken on a destructive channel.
    Grant {
        /// The device the channel lives on.
        device: DeviceId,
        /// The destructive channel the grant covers.
        channel: String,
        /// The cell attributed as holder of the grant.
        held_by: String,
    },
    /// A holder released its grant on a channel.
    ReleaseGrant {
        /// The device the channel lives on.
        device: DeviceId,
        /// The channel the grant covered.
        channel: String,
        /// The cell that held the grant.
        held_by: String,
    },
    /// A device was aborted (safety teardown).
    Abort {
        /// The device that was aborted.
        device: DeviceId,
        /// Why, as reported by the device.
        reason: String,
    },
    /// A cell was forgotten.
    Forget {
        /// The cell that was removed.
        name: String,
    },
    /// A FORGET teardown reached the transport and did not come back
    /// whole: the device is now in an unknown state and the adapter
    /// refuses to drive it ([`QuiltMhsAdapter::faults`]).
    Fault {
        /// The device whose state is no longer knowable from here.
        device: DeviceId,
        /// What the transport said, verbatim.
        reason: String,
    },
    /// A device whose teardown had faulted was stopped on a retry, and the
    /// fault is cleared.
    Reconciled {
        /// The device that was stopped.
        device: DeviceId,
        /// Why, as the device reported it.
        reason: String,
    },
}

/// Receipt for a FORGET — everything that teardown removed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ForgetReceipt {
    /// The cell that was forgotten.
    pub cell: String,
    /// Outbound links removed from the cell plus inbound links other cells
    /// had to it.
    pub links_removed: usize,
    /// Grants this cell held and lost through the forget.
    pub grants_released: usize,
    /// Devices aborted because this cell was the last holder of a grant on
    /// them (the FORGET safety default, A-10).
    pub devices_aborted: Vec<DeviceId>,
}

/// The quilt→MHS adapter. Generic over the [`MhsClient`] port; today you
/// use [`crate::mhs::mock::MockMHS`], tomorrow the real SDK behind the
/// same trait.
///
/// `Debug` reports counts (bound devices, cells, clock, grants), never the
/// transport or the cell values: an adapter's debug output ends up in
/// logs, and a transport may hold connections or credentials.
pub struct QuiltMhsAdapter<C: MhsClient> {
    client: C,
    cells: BTreeMap<String, Cell>,
    /// interlock grants: (device, channel) → cell(s) holding it
    grants: BTreeMap<(DeviceId, String), BTreeSet<String>>,
    /// The adapter's clock, in seconds. Advances only through
    /// [`QuiltMhsAdapter::tick`] (TICK_monotonicity).
    pub clock: f64,
    /// Every opcode event since construction, in order ([`OpEvent`]).
    /// Append-only; the laws are checked against it.
    pub journal: Vec<OpEvent>,
    /// Devices whose FORGET teardown could not be completed: the transport
    /// refused the release or the abort, so the adapter no longer knows
    /// whether they are latched, parked, or still running. Empty for every
    /// device the adapter has never failed to stop; cleared by
    /// [`QuiltMhsAdapter::reconcile`].
    faults: BTreeMap<DeviceId, String>,
    /// Teardowns a failed FORGET left pending: `(cell, device, channel)`.
    /// A retried FORGET of the same cell runs them again, which is why the
    /// adapter can drop the grant records it no longer stands behind
    /// without stranding the device unstopped.
    pending: Vec<(String, DeviceId, String)>,
}

impl<C: MhsClient> std::fmt::Debug for QuiltMhsAdapter<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let bound_devices: BTreeSet<&DeviceId> = self
            .cells
            .values()
            .filter_map(|c| c.binding.as_ref())
            .map(|b| &b.device)
            .collect();
        f.debug_struct("QuiltMhsAdapter")
            .field("bound_devices", &bound_devices.len())
            .field("cells", &self.cells.len())
            .field("clock", &self.clock)
            .field("grants", &self.grants.len())
            .finish_non_exhaustive()
    }
}

impl<C: MhsClient> QuiltMhsAdapter<C> {
    /// Build an adapter over a transport. The clock starts at 0 and the
    /// journal is empty; the transport is used as given, not reset.
    pub fn new(client: C) -> Self {
        QuiltMhsAdapter {
            client,
            cells: BTreeMap::new(),
            grants: BTreeMap::new(),
            clock: 0.0,
            journal: Vec::new(),
            faults: BTreeMap::new(),
            pending: Vec::new(),
        }
    }

    /// Access the underlying transport (federation tests use this).
    pub fn client_mut(&mut self) -> &mut C {
        &mut self.client
    }

    // ---- BIND -----------------------------------------------------------

    /// BIND a local cell to a value. Idempotent by law: `BIND(n,v);
    /// BIND(n,v) = BIND(n,v)` — the second identical bind journals
    /// nothing. Binding a different value to an existing name is an error
    /// (unbind first: FORGET).
    pub fn bind(&mut self, name: &str, value: MhsValue) -> MhsResult<()> {
        match self.cells.get(name) {
            Some(c) if c.value == value && c.binding.is_none() => Ok(()), // law: no-op
            Some(_) => Err(MhsError::BadValue(format!(
                "'{name}' already bound to a different value/binding"
            ))),
            None => {
                self.cells.insert(
                    name.to_string(),
                    Cell {
                        value: value.clone(),
                        links: BTreeSet::new(),
                        binding: None,
                        hands: BTreeSet::new(),
                    },
                );
                self.journal.push(OpEvent::Bind {
                    name: name.to_string(),
                    value,
                });
                Ok(())
            }
        }
    }

    /// BIND a cell to a device channel — the cell becomes the quilt-side
    /// address of an MHS-addressable resource. The manifest is fetched and
    /// the channel must exist. Writable channels are EFFECT-capable;
    /// readable-only channels are sensors (VIEW).
    pub fn bind_to_device(
        &mut self,
        name: &str,
        device: &DeviceId,
        channel: &str,
        hands: &[HandId],
    ) -> MhsResult<()> {
        // A bound cell is a claim about a channel; rebinding a live name
        // would silently drop its links and hands (FORGET it first).
        if self.cells.contains_key(name) {
            return Err(MhsError::BadValue(format!(
                "'{name}' is already bound; FORGET it before binding it to a device"
            )));
        }
        let manifest = self.client.manifest(device)?;
        // A manifest that fails validation is not a weaker envelope, it is
        // a hazard that looks like one: never bind to it.
        manifest.validate().map_err(|e| {
            MhsError::Transport(format!("{device} publishes an invalid manifest: {e}"))
        })?;
        let writable = manifest.writable.iter().find(|c| c.name == channel);
        let readable = manifest.readable.iter().find(|c| c.name == channel);
        let binding = match (writable, readable) {
            (Some(w), _) => DeviceBinding {
                device: device.clone(),
                channel: channel.to_string(),
                effect_capable: true,
                destructive: w.destructive,
            },
            (None, Some(_)) => DeviceBinding {
                device: device.clone(),
                channel: channel.to_string(),
                effect_capable: false,
                destructive: false,
            },
            (None, None) => return Err(MhsError::Unknown(format!("{device}:{channel}"))),
        };
        let value = self.client.read(device, channel)?.value;
        let cell = Cell {
            value,
            links: BTreeSet::new(),
            binding: Some(binding.clone()),
            hands: hands.iter().cloned().collect(),
        };
        self.cells.insert(name.to_string(), cell);
        self.journal.push(OpEvent::BindDevice {
            name: name.to_string(),
            device: device.clone(),
            channel: channel.to_string(),
        });
        Ok(())
    }

    /// Hands serving an existing cell (super-relevance bookkeeping).
    pub fn add_hand(&mut self, name: &str, hand: HandId) -> MhsResult<()> {
        let c = self
            .cells
            .get_mut(name)
            .ok_or_else(|| MhsError::Unknown(name.to_string()))?;
        c.hands.insert(hand);
        Ok(())
    }

    // ---- LINK -----------------------------------------------------------

    /// LINK a → b. Missing endpoints are implicitly BINDed to Null (the
    /// qm_link semantics from quilt-esp32's canon layer).
    pub fn link(&mut self, from: &str, to: &str) -> MhsResult<()> {
        for n in [from, to] {
            if !self.cells.contains_key(n) {
                self.cells.insert(
                    n.to_string(),
                    Cell {
                        value: MhsValue::Null,
                        links: BTreeSet::new(),
                        binding: None,
                        hands: BTreeSet::new(),
                    },
                );
            }
        }
        self.cells
            .get_mut(from)
            .unwrap()
            .links
            .insert(to.to_string());
        self.journal.push(OpEvent::Link {
            from: from.to_string(),
            to: to.to_string(),
        });
        Ok(())
    }

    /// Transitive closure of outbound links from `name` (LINK_transitivity:
    /// a→b + b→c ⟹ closure(a) ∋ c). Cycles terminate (visited set).
    pub fn link_closure(&self, name: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut stack: Vec<String> = self
            .cells
            .get(name)
            .map(|c| c.links.iter().cloned().collect())
            .unwrap_or_default();
        while let Some(n) = stack.pop() {
            if seen.insert(n.clone()) {
                if let Some(c) = self.cells.get(&n) {
                    stack.extend(c.links.iter().cloned());
                }
            }
        }
        seen
    }

    // ---- EFFECT ---------------------------------------------------------

    /// EFFECT: make a cell take a value. Local cells set locally. Cells
    /// bound to a writable device channel write through the MHS port; the
    /// DEVICE enforces its envelope (out-of-limit → `SafetyViolation`,
    /// destructive without grant → `GrantRequired`). The value also
    /// propagates along links until it lands on a device-bound tail —
    /// a sensor→formula→actuator chain is three cells and one write.
    ///
    /// Two guarantees hold when the call returns `Err`:
    ///
    /// - **Every local cell is put back.** A chain `deg → mid → arm`
    ///   commanded to 250° is refused by the arm; `deg` and `mid` do not
    ///   keep 250° — the quilt's picture of the machine never disagrees
    ///   with the machine. Device writes that had already landed before
    ///   the refusal are not undone (a device cannot be un-written);
    ///   they stay in the journal as `EffectDevice` events, and no
    ///   `Effect` event is recorded for the call.
    /// - **Cycles terminate.** Each cell is visited at most once per call,
    ///   so `a → b → a` sets both and returns instead of recursing forever.
    pub fn effect(&mut self, name: &str, value: MhsValue) -> MhsResult<Vec<Sample>> {
        // Undo log: every cell whose cached value changes is recorded with
        // its old value, so a refusal costs only the cells the effect
        // actually touched (not a snapshot of the whole quilt).
        let mut undo: Vec<(String, MhsValue)> = Vec::new();
        let mut samples = Vec::new();
        let mut visited = BTreeSet::new();
        if let Err(e) = self.effect_inner(name, &value, &mut samples, &mut visited, &mut undo) {
            for (n, old) in undo.into_iter().rev() {
                if let Some(c) = self.cells.get_mut(&n) {
                    c.value = old;
                }
            }
            return Err(e);
        }
        self.journal.push(OpEvent::Effect {
            name: name.to_string(),
            value,
        });
        Ok(samples)
    }

    fn effect_inner(
        &mut self,
        name: &str,
        value: &MhsValue,
        samples: &mut Vec<Sample>,
        visited: &mut BTreeSet<String>,
        undo: &mut Vec<(String, MhsValue)>,
    ) -> MhsResult<()> {
        // each cell at most once per call — cycles in the cell graph are
        // legal, infinite loops are not
        if !visited.insert(name.to_string()) {
            return Ok(());
        }
        let Some(cell) = self.cells.get(name) else {
            return Err(MhsError::Unknown(name.to_string()));
        };
        match &cell.binding {
            Some(b) if b.effect_capable => {
                let (device, channel) = (b.device.clone(), b.channel.clone());
                self.ensure_drivable(&device)?;
                let s = self.client.write(&device, &channel, value.clone())?;
                samples.push(s);
                // Not on the undo log: the device now holds this value, so
                // the quilt's cached picture of it must keep it too.
                let cell = self.cells.get_mut(name).unwrap();
                cell.value = value.clone();
                self.journal.push(OpEvent::EffectDevice {
                    name: name.to_string(),
                    device,
                    channel,
                    value: value.clone(),
                });
            }
            Some(_) => {
                // sensor-bound cell: reads only, cannot take effects
                return Err(MhsError::BadValue(format!(
                    "'{name}' is bound to a read-only channel"
                )));
            }
            None => {
                let cell = self.cells.get_mut(name).unwrap();
                undo.push((name.to_string(), cell.value.clone()));
                cell.value = value.clone();
            }
        }
        let links: Vec<String> = self
            .cells
            .get(name)
            .map(|c| c.links.iter().cloned().collect())
            .unwrap_or_default();
        for l in links {
            if let Some(c) = self.cells.get(&l) {
                if c.binding
                    .as_ref()
                    .map(|b| b.effect_capable)
                    .unwrap_or(false)
                    || c.binding.is_none()
                {
                    self.effect_inner(&l, value, samples, visited, undo)?;
                }
            }
        }
        Ok(())
    }

    /// EFFECT a batch. Batching is associative by construction: every
    /// grouping of the same steps lands the same values on the same
    /// channels in the same order (EFFECT_associativity — see tests).
    pub fn effect_batch(&mut self, steps: Vec<(String, MhsValue)>) -> MhsResult<Vec<Sample>> {
        let mut samples = Vec::new();
        for (name, value) in steps {
            samples.extend(self.effect(&name, value)?);
        }
        Ok(samples)
    }

    // ---- VIEW -----------------------------------------------------------

    /// VIEW: read a cell. Device-bound cells read telemetry through the
    /// MHS port; local cells read local state. Pure: VIEW never mutates
    /// device state, never journals a write, never advances the clock
    /// (VIEW_purity — enforced in tests).
    pub fn view(&mut self, name: &str) -> MhsResult<MhsValue> {
        let Some(cell) = self.cells.get(name) else {
            return Err(MhsError::Unknown(name.to_string()));
        };
        match cell.binding.clone() {
            Some(b) => {
                let s = self.client.read(&b.device, &b.channel)?;
                let cell = self.cells.get_mut(name).unwrap();
                cell.value = s.value.clone();
                self.journal.push(OpEvent::View {
                    name: name.to_string(),
                });
                Ok(s.value)
            }
            None => {
                self.journal.push(OpEvent::View {
                    name: name.to_string(),
                });
                Ok(cell.value.clone())
            }
        }
    }

    // ---- TICK -----------------------------------------------------------

    /// TICK: advance the quilt clock one step and drain the machine side
    /// (`poll` on the MHS port — the device's own control loop). The
    /// clock only advances: `dt <= 0` is an error, and time never moves
    /// backward (TICK_monotonicity).
    pub fn tick(&mut self, dt: f64) -> MhsResult<f64> {
        if !(dt.is_finite() && dt > 0.0) {
            return Err(MhsError::NotMonotonic);
        }
        // Drain the transport first. A transport WITH a loop step that
        // refuses this dt (its clock would overflow, say) must not leave
        // the quilt clock advanced past a machine that stood still; one
        // WITHOUT a loop step (real async devices) reports `Transport` and
        // monotonic local time still holds on its own.
        if let Err(e) = self.client.poll(dt) {
            if !matches!(e, MhsError::Transport(_)) {
                return Err(e);
            }
        }
        self.clock += dt;
        self.journal.push(OpEvent::Tick { dt, t: self.clock });
        Ok(self.clock)
    }

    // ---- interlocks (forgettable safety state) --------------------------

    /// Hold an interlock grant for a destructive channel, attributed to a
    /// cell. This is the "explicit grant" half of the forking rule: no
    /// destructive op without one. The holder must be a live cell: a
    /// grant attributed to a name that is not a cell could never be
    /// FORGOTTEN, and the teardown would never fire.
    pub fn grant(&mut self, held_by: &str, device: &DeviceId, channel: &str) -> MhsResult<()> {
        if !self.cells.contains_key(held_by) {
            return Err(MhsError::Unknown(format!(
                "'{held_by}' is not a cell; a grant must be held by a live cell so FORGET can release it"
            )));
        }
        self.ensure_drivable(device)?;
        self.client.hold_grant(device, channel)?;
        self.grants
            .entry((device.clone(), channel.to_string()))
            .or_default()
            .insert(held_by.to_string());
        self.journal.push(OpEvent::Grant {
            device: device.clone(),
            channel: channel.to_string(),
            held_by: held_by.to_string(),
        });
        Ok(())
    }

    /// Which cells hold grants on which channels (interlock state is
    /// inspectable — and forgettable — as first-class state).
    ///
    /// A device with a teardown fault ([`QuiltMhsAdapter::faults`]) never
    /// appears here for the grant the transport took back: the adapter does
    /// not stand behind an interlock it cannot confirm.
    ///
    /// What is left is the adapter's own record of grants it asked the
    /// transport to hold, not a readback from the device. A transport that
    /// drops a grant on its own side — an abort from a failed program, an
    /// estop pressed at the machine — is not asked, and MHS has no surface
    /// that reports it, so a holder can still be listed here after the
    /// device took the interlock back. That staleness only ever points the
    /// safe way: nothing is unlocked by reading this map, the device refuses
    /// the write with `GrantRequired`, and the cell has to earn the grant
    /// again.
    pub fn interlocks(&self) -> &BTreeMap<(DeviceId, String), BTreeSet<String>> {
        &self.grants
    }

    /// Devices this adapter tried to stop and could not, with what the
    /// transport said about each.
    ///
    /// When a FORGET's release or abort fails, the device's latch and park
    /// state is unknowable from here: the grant may be gone while the
    /// mechanism is still live. The adapter treats that as latched-unknown
    /// and refuses to drive the device — EFFECT and grant both come back
    /// [`MhsError::Aborted`] — until the fault is reconciled. Reads and
    /// [`manifest`](QuiltMhsAdapter::manifest) still work: an operator has
    /// to see the machine to decide what it is.
    pub fn faults(&self) -> &BTreeMap<DeviceId, String> {
        &self.faults
    }

    /// Confirm the machine stopped: re-issue the abort a failed FORGET
    /// could not complete, and clear the fault when the transport answers.
    ///
    /// This is the operator's path, not an agent's convenience: the fault
    /// exists because a stop was not confirmed, and the only way to clear
    /// it honestly is to stop the device again. A retry that fails keeps
    /// the fault (with the transport's newest reason) and says so. On
    /// success the abort dropped every grant at the transport (A-13) and the
    /// adapter's records of them go with it, exactly as in FORGET.
    pub fn reconcile(&mut self, device: &DeviceId) -> MhsResult<AbortReceipt> {
        if !self.faults.contains_key(device) {
            return Err(MhsError::Unknown(format!(
                "{device} has no teardown fault to reconcile"
            )));
        }
        let receipt = match self
            .client
            .abort(device, "operator reconciliation of a failed teardown")
        {
            Ok(receipt) => receipt,
            Err(e) => {
                self.faults.insert(device.clone(), e.to_string());
                self.journal.push(OpEvent::Fault {
                    device: device.clone(),
                    reason: e.to_string(),
                });
                return Err(e);
            }
        };
        let dropped: Vec<(DeviceId, String)> = self
            .grants
            .keys()
            .filter(|(d, _)| d == device)
            .cloned()
            .collect();
        for key in dropped {
            if let Some(holders) = self.grants.remove(&key) {
                for h in holders {
                    self.journal.push(OpEvent::ReleaseGrant {
                        device: key.0.clone(),
                        channel: key.1.clone(),
                        held_by: h,
                    });
                }
            }
        }
        self.faults.remove(device);
        self.pending.retain(|p| &p.1 != device);
        self.journal.push(OpEvent::Reconciled {
            device: device.clone(),
            reason: receipt.reason.clone(),
        });
        Ok(receipt)
    }

    /// Refuse to drive a device this adapter failed to stop. Fail closed:
    /// an unknown latch state is treated as latched, which is the direction
    /// that cannot start something moving.
    fn ensure_drivable(&self, device: &DeviceId) -> MhsResult<()> {
        match self.faults.get(device) {
            Some(why) => Err(MhsError::Aborted(format!(
                "{device} was not stopped: its FORGET teardown failed at the transport ({why}); \
                 its latch state is unknown and this adapter refuses it until it is reconciled"
            ))),
            None => Ok(()),
        }
    }

    /// Record that a teardown did not complete: the device is suspect, the
    /// pending list remembers what was owed, and the journal says so.
    fn fault(&mut self, device: &DeviceId, channel: &str, cell: &str, reason: &str) {
        self.faults.insert(device.clone(), reason.to_string());
        if !self
            .pending
            .iter()
            .any(|p| p.0 == cell && &p.1 == device && p.2 == channel)
        {
            self.pending
                .push((cell.to_string(), device.clone(), channel.to_string()));
        }
        self.journal.push(OpEvent::Fault {
            device: device.clone(),
            reason: reason.to_string(),
        });
    }

    // ---- FORGET ----------------------------------------------------------

    /// FORGET: remove a cell and every trace the laws can see — its
    /// links, inbound links, and its grants. Safety default: when this
    /// cell was the last holder of a grant on `(device, channel)`, the
    /// adapter releases that grant at the transport and ABORTS the device
    /// (parks it) — and because an abort drops every grant on the device
    /// (A-13), the adapter's records of the device's other grants go too.
    /// Interlocks are first-class forgettable state; forgetting them
    /// tears the machine down safely (FORGET_completeness — see tests).
    ///
    /// FORGET fails CLOSED. If the transport refuses the release or the
    /// abort, the device's state is no longer knowable from here — it may
    /// be unlatched and still running — so the adapter records a fault
    /// ([`QuiltMhsAdapter::faults`]), stops standing behind the grants it
    /// could not confirm, and refuses to drive that device again until an
    /// operator [`reconcile`](QuiltMhsAdapter::reconcile)s it. The cell is
    /// left in place and the teardown stays pending, so a retried FORGET
    /// finishes the job rather than reporting a stop that never happened.
    /// Nothing here ever reports success for a machine it failed to stop.
    pub fn forget(&mut self, name: &str) -> MhsResult<ForgetReceipt> {
        let Some(cell) = self.cells.get(name) else {
            return Err(MhsError::Unknown(name.to_string()));
        };
        let mut receipt = ForgetReceipt {
            cell: name.to_string(),
            ..Default::default()
        };

        // 1. release grants held by this cell; abort devices whose last
        //    holder just left. The transport is told BEFORE the cell or its
        //    links are touched, so a transport error that forces a fault
        //    leaves the whole cell — links, bindings, grants — exactly as it
        //    was and the retried FORGET is the same call, not a second one
        //    reporting a different teardown.
        // What this cell still owes a teardown for: the grants it holds,
        // plus the ones a failed FORGET left pending (whose records were
        // dropped with the fault, so they would otherwise vanish).
        let mut owed: BTreeSet<(DeviceId, String)> = self
            .grants
            .iter()
            .filter(|(_, holders)| holders.contains(name))
            .map(|((d, c), _)| (d.clone(), c.clone()))
            .collect();
        owed.extend(
            self.pending
                .iter()
                .filter(|p| p.0 == name)
                .map(|p| (p.1.clone(), p.2.clone())),
        );
        let held: Vec<(DeviceId, String)> = owed.into_iter().collect();
        for (device, channel) in &held {
            let remaining = self
                .grants
                .get(&(device.clone(), channel.clone()))
                .map(|h| h.len().saturating_sub(1))
                .unwrap_or(0);
            if remaining > 0 {
                // other holders keep this interlock alive
                if let Some(holders) = self.grants.get_mut(&(device.clone(), channel.clone())) {
                    holders.remove(name);
                }
                receipt.grants_released += 1;
                self.journal.push(OpEvent::ReleaseGrant {
                    device: device.clone(),
                    channel: channel.clone(),
                    held_by: name.to_string(),
                });
                continue;
            }
            // Last holder out → safety teardown. release_grant before
            // abort: an abort that left the device's grant set intact
            // would let a destructive write through, with no new grant,
            // the moment an operator cleared the latch.
            if let Err(e) = self.client.release_grant(device, channel) {
                // Nothing changed at the transport and nothing has
                // changed here either, except that this device is now
                // suspect: the release was supposed to happen.
                self.fault(device, channel, name, &e.to_string());
                return Err(e);
            }
            // The release landed, so this cell's hold is over — whatever
            // the abort does next, the adapter will not claim a grant the
            // transport has taken back.
            let key = (device.clone(), channel.clone());
            if let Some(holders) = self.grants.get_mut(&key) {
                holders.remove(name);
                // A grant held by nobody is not a grant: leave no empty set
                // behind pretending to be interlock state.
                if holders.is_empty() {
                    self.grants.remove(&key);
                }
                // The transport took this one back, so it counts as
                // released and the journal says so — whatever the abort
                // that follows manages to do.
                receipt.grants_released += 1;
                self.journal.push(OpEvent::ReleaseGrant {
                    device: device.clone(),
                    channel: channel.clone(),
                    held_by: name.to_string(),
                });
            }
            let receipt_ab = match self.client.abort(device, "last interlock forgotten") {
                Ok(receipt) => receipt,
                Err(e) => {
                    // Fail closed. The grant is gone at the transport and
                    // the device was NOT latched or parked; the honest
                    // state is "unknown", and unknown is refused.
                    self.fault(device, channel, name, &e.to_string());
                    return Err(e);
                }
            };
            self.faults.remove(device);
            self.pending.retain(|p| &p.1 != device);
            // The abort dropped EVERY grant on this device at the
            // transport (A-13). Drop them here too, or `interlocks()`
            // would report grants the transport no longer honours.
            let dropped: Vec<(DeviceId, String)> = self
                .grants
                .keys()
                .filter(|(d, _)| d == device)
                .cloned()
                .collect();
            for key in dropped {
                if let Some(holders) = self.grants.remove(&key) {
                    for h in holders {
                        receipt.grants_released += 1;
                        self.journal.push(OpEvent::ReleaseGrant {
                            device: key.0.clone(),
                            channel: key.1.clone(),
                            held_by: h,
                        });
                    }
                }
            }
            receipt.devices_aborted.push(device.clone());
            self.journal.push(OpEvent::Abort {
                device: device.clone(),
                reason: receipt_ab.reason,
            });
        }

        // 2. the cell's links, and the cell itself. Only now — the transport
        //    has agreed to stop everything this cell held the last key to.
        //    A FORGET that failed above never reaches this point, so a
        //    failed teardown cannot leave a live cell quietly disconnected.
        receipt.links_removed += cell.links.len();
        for other in self.cells.values_mut() {
            if other.links.remove(name) {
                receipt.links_removed += 1;
            }
        }

        // 3. the cell itself
        self.cells.remove(name);
        self.journal.push(OpEvent::Forget {
            name: name.to_string(),
        });
        Ok(receipt)
    }

    // ---- super-relevance --------------------------------------------------

    /// Hand-count per device channel: how many distinct hands are served
    /// by cells bound to it. Super-relevance: a channel satisfying
    /// multiple hands is more fit than one satisfying a single hand.
    pub fn channel_relevance(&self) -> BTreeMap<(DeviceId, String), usize> {
        let mut rel = BTreeMap::new();
        for cell in self.cells.values() {
            if let Some(b) = &cell.binding {
                if !cell.hands.is_empty() {
                    *rel.entry((b.device.clone(), b.channel.clone()))
                        .or_insert(0) += cell.hands.len();
                }
            }
        }
        rel
    }

    /// Channels ranked by super-relevance (most hands first).
    pub fn ranked_channels(&self) -> Vec<((DeviceId, String), usize)> {
        let mut v: Vec<_> = self.channel_relevance().into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    }

    // ---- pass-throughs -----------------------------------------------------

    /// Devices visible on the transport ([`MhsClient::discover`]). The
    /// adapter does not track devices itself; this asks the transport.
    pub fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.client.discover()
    }

    /// A device's manifest, straight from the transport
    /// ([`MhsClient::manifest`]). Not cached: the device's answer is
    /// returned every time, so a device that changes its envelope mid-run
    /// is visible here.
    pub fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.client.manifest(device)
    }

    /// Run a chained program ("code file") through the port directly.
    pub fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        // A program is a batch of commands: a device the adapter failed to
        // stop is refused here too, not just on a single EFFECT.
        for step in &steps {
            self.ensure_drivable(&step.device)?;
        }
        self.client.run_program(steps)
    }
}
