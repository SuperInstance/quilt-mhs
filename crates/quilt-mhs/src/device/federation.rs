//! Inter-quilt federation: two quilt runtimes operating each other
//! through MHS-shaped messaging. Runtime A's controller binds cells to
//! runtime B's device profile and vice versa — the same
//! [`QuiltDeviceProfile`] surface an external agent (Claude, another
//! fleet) would see, exercised by a quilt on the other end.
//!
//! [`FederationLink`] is a transport handle: it owns a share of the
//! remote runtime. In-process today; the day the real MHS transport
//! lands, `FederationLink` is the single file that changes (see
//! PORTING.md §Swapping the transport).

use crate::controller::QuiltMhsAdapter;
use crate::device::QuiltDeviceProfile;
use crate::mhs::client::MhsClient;
use crate::mhs::types::*;
use std::sync::{Arc, Mutex};

/// A transport handle to a remote quilt-as-MHS-device. All MHS messages
/// (discover/manifest/read/write/program/abort/grant/poll) cross this
/// link. Swap the body of these methods for a real MHS transport and the
/// federation test suite runs unchanged against real remote runtimes.
///
/// Today the "remote" is an [`Arc<Mutex<QuiltDeviceProfile>>`] in the same
/// process: each method locks the profile, delegates, and unlocks. Several
/// links may point at the same `Arc`; they share device state and the
/// latch. The link holds no state of its own.
pub struct FederationLink {
    remote: Arc<Mutex<QuiltDeviceProfile>>,
}

// Deliberately terse: the remote is a shared sheet whose full state is
// available through `FederationPair::sheet`; printing it here would both
// be noisy and take the lock.
impl std::fmt::Debug for FederationLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FederationLink {{ .. }}")
    }
}

impl FederationLink {
    /// Point a link at a shared device profile. The caller keeps its own
    /// `Arc` if it wants operator-side access to the same sheet.
    pub fn to(remote: Arc<Mutex<QuiltDeviceProfile>>) -> Self {
        FederationLink { remote }
    }
}

impl MhsClient for FederationLink {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.remote.lock().unwrap().discover()
    }
    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.remote.lock().unwrap().manifest(device)
    }
    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.remote.lock().unwrap().read(device, channel)
    }
    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        self.remote.lock().unwrap().write(device, channel, value)
    }
    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        // A program must apply atomically against the remote; hold the
        // lock across the whole sequence.
        let mut remote = self.remote.lock().unwrap();
        let mut done = 0;
        for s in steps {
            match remote.write(&s.device, &s.channel, s.value) {
                Ok(_) => done += 1,
                Err(e) => {
                    // All-or-abort (A-5): latch the remote sheet. A step
                    // naming a foreign device is a rejected step too — the
                    // earlier steps must not stay applied on an unlatched
                    // sheet — so the abort targets the remote's own id.
                    let own = s.device.clone();
                    let target = if remote.discover().map(|d| d.contains(&own)).unwrap_or(false) {
                        own
                    } else {
                        remote
                            .discover()
                            .ok()
                            .and_then(|d| d.into_iter().next())
                            .unwrap_or(own)
                    };
                    let _ = remote.abort(&target, "federated program step rejected");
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
        self.remote.lock().unwrap().abort(device, reason)
    }
    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.remote.lock().unwrap().hold_grant(device, channel)
    }
    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.remote.lock().unwrap().release_grant(device, channel)
    }
    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        self.remote.lock().unwrap().poll(dt)
    }
}

/// Two quilt runtimes, each exposing a sheet as an MHS device and each
/// holding a controller pointed at the other — the federation pair used
/// by `tests/federation.rs` to prove inter-quilt operation end to end.
///
/// The pairing is crossed: `a` is the controller that drives sheet B, and
/// `b` is the controller that drives sheet A. Use [`FederationPair::sheet`]
/// to inspect a sheet directly (operator-side, bypassing the link).
pub struct FederationPair {
    /// The controller on side A. Its transport is a [`FederationLink`] to
    /// sheet **B**, so every effect issued here lands on B's sheet.
    pub a: QuiltMhsAdapter<FederationLink>,
    /// The controller on side B. Its transport is a [`FederationLink`] to
    /// sheet **A**, so every effect issued here lands on A's sheet.
    pub b: QuiltMhsAdapter<FederationLink>,
    sheet_a: Arc<Mutex<QuiltDeviceProfile>>,
    sheet_b: Arc<Mutex<QuiltDeviceProfile>>,
}

impl std::fmt::Debug for FederationPair {
    // The adapters have no Debug impl (their journals are unbounded), so
    // this summarises the two sheets plus the adapters' clocks and journal
    // lengths. A poisoned lock is reported rather than panicked on.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("FederationPair");
        match self.sheet_a.lock() {
            Ok(sheet) => d.field("sheet_a", &*sheet),
            Err(_) => d.field("sheet_a", &"<lock poisoned>"),
        };
        match self.sheet_b.lock() {
            Ok(sheet) => d.field("sheet_b", &*sheet),
            Err(_) => d.field("sheet_b", &"<lock poisoned>"),
        };
        d.field("a_clock", &self.a.clock)
            .field("b_clock", &self.b.clock)
            .field("a_journal_len", &self.a.journal.len())
            .field("b_journal_len", &self.b.journal.len())
            .finish()
    }
}

impl FederationPair {
    /// Wire two demo sheets together. `a` drives `b`'s sheet; `b` drives
    /// `a`'s sheet. The sheets are [`QuiltDeviceProfile::demo`] instances
    /// named `quilt-A` and `quilt-B`.
    pub fn demo() -> Self {
        let sheet_a = Arc::new(Mutex::new(QuiltDeviceProfile::demo("quilt-A")));
        let sheet_b = Arc::new(Mutex::new(QuiltDeviceProfile::demo("quilt-B")));
        FederationPair {
            a: QuiltMhsAdapter::new(FederationLink::to(sheet_b.clone())),
            b: QuiltMhsAdapter::new(FederationLink::to(sheet_a.clone())),
            sheet_a,
            sheet_b,
        }
    }

    /// Direct (operator-side) peek at a sheet — for assertions only. The
    /// guard bypasses the MHS seam: writes made through it skip the
    /// envelope, so production code should go through `a`/`b` instead.
    /// Panics if the sheet's lock is poisoned.
    pub fn sheet(&self, which: PairSide) -> std::sync::MutexGuard<'_, QuiltDeviceProfile> {
        match which {
            PairSide::A => self.sheet_a.lock().unwrap(),
            PairSide::B => self.sheet_b.lock().unwrap(),
        }
    }
}

/// Which side of a [`FederationPair`] a call refers to.
pub enum PairSide {
    /// Side A: the controller `a`, which drives sheet B. `sheet(A)` is the
    /// sheet driven *by* `b`.
    A,
    /// Side B: the controller `b`, which drives sheet A. `sheet(B)` is the
    /// sheet driven *by* `a`.
    B,
}
