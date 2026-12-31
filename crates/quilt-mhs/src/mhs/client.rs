//! The controller-side port: everything quilt needs FROM a Model Hardware
//! Standard implementation, behind one trait. This is the seam that
//! isolates the announced-but-unreleased MHS spec from the quilt core.
//!
//! Design rule (ports-and-adapters): the adapter code in `controller`
//! knows ONLY this trait and the types in `mhs::types`. When Anthropic
//! ships the real MHS SDK, you write one new `MhsClient` impl and run the
//! same conformance suite (`mhs::conformance`) against it. Nothing else
//! changes.

use crate::mhs::types::*;

/// The port every MHS transport implements — the one contract the rest of
/// the crate is built on. Modeled on the announced surface (2026-08-27):
///
/// - **Discovery**: "each device discoverable in a standard format, so that
///   devices and agents can find each other and communicate across
///   networks" → [`MhsClient::discover`] + [`MhsClient::manifest`].
/// - **Primitives**: read ("get temperature") / write ("set temperature") →
///   [`MhsClient::read`] / [`MhsClient::write`].
/// - **Code files**: chained driver commands the device runs without the
///   agent reasoning at every step → [`MhsClient::run_program`].
/// - **Safety**: limits the driver "will enforce", and hardware-error
///   recovery → [`MhsClient::abort`] (surface assumed, A-6).
///
/// Intentionally synchronous — quilt's engine is sync at the core and
/// async happens at the boundary (quilt-rust architecture note). Real
/// transports wrap this trait and block, spawn, or await as they please.
///
/// # The six required methods
///
/// Every transport implements these; there is no default:
///
/// - [`MhsClient::discover`] — the device ids this transport can reach.
/// - [`MhsClient::manifest`] — a device's reference file (identity,
///   channels, tags, enforced limits), exactly as the device declares it.
/// - [`MhsClient::read`] — one channel's current value with the device
///   clock.
/// - [`MhsClient::write`] — enforce the envelope, then land the value and
///   return the resulting sample.
/// - [`MhsClient::run_program`] — run the steps in order; all-or-abort.
/// - [`MhsClient::abort`] — latch one device against further writes.
///
/// # The five provided methods
///
/// Each has a default a transport overrides when it can do better:
///
/// - [`MhsClient::hold_grant`] and [`MhsClient::release_grant`] — the
///   interlock for destructive channels (A-7). Default: refuse, with
///   [`MhsError::Transport`]. A transport with no grant surface must also
///   refuse destructive *writes* — it may not accept them ungranted.
/// - [`MhsClient::poll`] — advance the device's own control loop by `dt`
///   seconds (A-8). Default: refuse, with [`MhsError::Transport`]; the
///   adapter treats that as "device time advances elsewhere" and keeps its
///   own clock.
/// - [`MhsClient::disturb`] — operator-side fault injection (A-15).
///   Default: refuse. Simulators implement it; transports facing real
///   hardware must not; no agent-facing surface exposes it.
/// - [`MhsClient::preflight`] — dry-run a write against the published
///   manifest (A-18). Default: the manifest-based check; simulators
///   override it with their real envelope check.
///
/// # The guarantees each implementation must honor
///
/// 1. **Reads are pure.** [`MhsClient::read`] never changes device state,
///    never advances the device clock, and never journals. Two reads with
///    no write between them return the same value.
/// 2. **A rejected write changes nothing.** When [`MhsClient::write`]
///    returns [`Err`], the channel's value, the device clock and every
///    rate-limit bookkeeping entry are exactly as they were. There is no
///    "clamp and accept": an out-of-limit value is refused, never adjusted.
/// 3. **The envelope is checked before the interlock, in a fixed order.**
///    Mirror the order of `SimDevice::enforce` in `mhs::mock`, which the
///    conformance suite pins:
///    1. device latched after an abort → [`MhsError::Aborted`];
///    2. channel exists and is writable → [`MhsError::Unknown`];
///    3. value is sane for the channel's [`ChannelKind`] (non-finite
///       numbers and wrong-shaped values) → [`MhsError::BadValue`];
///    4. inside the declared range, the enforced channel limit and the
///       write rate → [`MhsError::SafetyViolation`];
///    5. destructive and ungranted → [`MhsError::GrantRequired`].
///
///    Steps 3–4 run before step 5 on purpose: an out-of-limit value is
///    wrong no matter who is asking, and answering "get a grant" when the
///    real problem is "250 µL overflows the well" sends the agent down the
///    wrong recovery path.
///
/// # New transports
///
/// Any new transport must pass [`crate::mhs::conformance::run_conformance`]
/// before it is trusted; the checks marked (A-n) encode assumptions and may
/// legitimately disagree with a real SDK, the rest may not.
pub trait MhsClient {
    /// List devices visible on this transport (A-3: a finite list, not a
    /// subscription).
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>>;

    /// Fetch a device's reference-file manifest (characteristics,
    /// channels, tags, enforced safety limits). The manifest is the
    /// device's own claim; callers that bind to it should run
    /// [`DeviceManifest::validate`] first.
    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest>;

    /// Read one channel; returns a telemetry sample. Reads must be pure:
    /// they never mutate device state.
    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample>;

    /// Write one channel. The DEVICE enforces its safety envelope; a
    /// rejected write leaves state unchanged and returns
    /// [`MhsError::SafetyViolation`] or [`MhsError::GrantRequired`].
    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample>;

    /// Run a chained program (a "code file"): a deterministic sequence of
    /// writes the device executes itself. All-or-abort.
    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt>;

    /// Abort / emergency teardown for one device. Post-abort the device
    /// refuses writes until an operator clears it (A-6).
    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt>;

    /// Hold an interlock grant for a destructive channel (A-7). Default:
    /// unsupported — simple transports may have no grant surface and
    /// simply reject destructive writes outright.
    fn hold_grant(&mut self, _device: &DeviceId, _channel: &str) -> MhsResult<()> {
        Err(MhsError::Transport(
            "grants unsupported on this transport".into(),
        ))
    }

    /// Release a previously held grant (A-7). Default: unsupported.
    fn release_grant(&mut self, _device: &DeviceId, _channel: &str) -> MhsResult<()> {
        Err(MhsError::Transport(
            "grants unsupported on this transport".into(),
        ))
    }

    /// Advance transport/device time and drain pending work — the
    /// machine's own control-loop step (A-8). Real devices run their loops
    /// asynchronously; this is the sync seam the adapter's TICK calls.
    /// Default: unsupported (device time advances elsewhere).
    fn poll(&mut self, _dt: f64) -> MhsResult<f64> {
        Err(MhsError::Transport(
            "poll unsupported on this transport".into(),
        ))
    }

    /// Operator-side fault injection (A-15): set a channel's value without
    /// asking the envelope, because physics does not ask permission — a
    /// lock breaks, a door blows open. Simulators implement it; a
    /// transport facing real hardware MUST NOT. No agent-facing surface
    /// (MCP tools, agent CLI commands) ever exposes it: agents never get
    /// to pretend to be physics. Default: unsupported.
    fn disturb(
        &mut self,
        _device: &DeviceId,
        _channel: &str,
        _value: MhsValue,
    ) -> MhsResult<Sample> {
        Err(MhsError::Transport(
            "fault injection is not supported on this transport".into(),
        ))
    }

    /// Dry-run a write (A-18): "would the device accept this value on this
    /// channel?" — answered without touching the device. The default
    /// implementation decides from the published manifest alone: channel
    /// exists and is writable, value is of the channel's kind and finite,
    /// value inside the declared range and enforced limit. It cannot see
    /// the latch state, the write-rate window or held grants, and says so
    /// through [`PreflightReport::requires_grant`]. Transports that can
    /// answer exactly (simulators) override it with their real check.
    fn preflight(
        &mut self,
        device: &DeviceId,
        channel: &str,
        value: MhsValue,
    ) -> MhsResult<PreflightReport> {
        let manifest = self.manifest(device)?;
        let key = format!("{device}:{channel}");
        let Some(ch) = manifest.writable.iter().find(|c| c.name == channel) else {
            return Err(MhsError::Unknown(key));
        };
        let mut violations = Vec::new();
        if let MhsValue::Float(v) = &value {
            if !v.is_finite() {
                violations.push(format!("{key}: NaN and infinities are never values"));
            }
        }
        if !ch.kind.accepts(&value) {
            violations.push(format!("{key}: channel is {:?}, got {value:?}", ch.kind));
        }
        if let Some((lo, hi)) = ch.range {
            if !crate::mhs::types::interval_contains(&value, lo, hi) {
                violations.push(format!(
                    "{key}: value {value:?} outside declared range {lo}..={hi}"
                ));
            }
        }
        if let Some((lo, hi)) = manifest.safety.channel_limits.get(channel) {
            if !crate::mhs::types::interval_contains(&value, *lo, *hi) {
                violations.push(format!(
                    "{key}: value {value:?} outside enforced limit {lo}..={hi}"
                ));
            }
        }
        Ok(PreflightReport {
            accepted: violations.is_empty(),
            violations,
            requires_grant: ch.destructive && manifest.safety.destructive_requires_grant,
        })
    }
}

/// A boxed transport is still a transport: every call is forwarded to the
/// transport inside the box. [`MhsClient`] is object-safe, but a box
/// around a trait object does not implement the trait on its own, and
/// code that chooses a transport at run time (the scenario runner, the
/// CLI) wants one adapter type for all of them.
impl MhsClient for Box<dyn MhsClient> {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        (**self).discover()
    }

    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        (**self).manifest(device)
    }

    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        (**self).read(device, channel)
    }

    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        (**self).write(device, channel, value)
    }

    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        (**self).run_program(steps)
    }

    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        (**self).abort(device, reason)
    }

    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        (**self).hold_grant(device, channel)
    }

    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        (**self).release_grant(device, channel)
    }

    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        (**self).poll(dt)
    }

    fn disturb(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        (**self).disturb(device, channel, value)
    }

    fn preflight(
        &mut self,
        device: &DeviceId,
        channel: &str,
        value: MhsValue,
    ) -> MhsResult<PreflightReport> {
        (**self).preflight(device, channel, value)
    }
}
