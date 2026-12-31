//! Preflight, pinned from outside the crate: what the trait's default
//! answer is, what the simulator's exact one adds, and exactly where the two
//! must differ.
//!
//! The default implementation is what every transport gets for free. It
//! reads the published manifest and decides kind, finiteness, range and
//! limit — and nothing else, because a manifest says nothing about a latch,
//! the write-rate window or a held grant. `Lab` overrides it with the
//! device's real envelope check, so its answer is what a write would be
//! told.
//!
//! To run the default against the same state, `ManifestOnly` wraps a lab
//! and forwards every call EXCEPT `preflight`: writes, grants and aborts
//! reach the lab, and the default answers from the manifest alone. Where
//! the two disagree, the test says which one is right and why.

use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::mock::MockMHS;
use quilt_mhs::mhs::types::*;
use quilt_mhs::QuiltDeviceProfile;

const ARM: &str = "mock-arm-01";
const THERMAL: &str = "mock-thermal-01";
const PLATE: &str = "mock-plate-handler-01";

fn f(x: f64) -> MhsValue {
    MhsValue::Float(x)
}

fn id(name: &str) -> DeviceId {
    name.to_string()
}

/// Forwards every call to the transport inside it except `preflight`, so
/// the trait's default — the manifest and nothing else — is what answers
/// the dry run.
struct ManifestOnly<C>(C);

impl<C: MhsClient> MhsClient for ManifestOnly<C> {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.0.discover()
    }

    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.0.manifest(device)
    }

    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.0.read(device, channel)
    }

    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        self.0.write(device, channel, value)
    }

    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        self.0.run_program(steps)
    }

    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        self.0.abort(device, reason)
    }

    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.0.hold_grant(device, channel)
    }

    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.0.release_grant(device, channel)
    }

    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        self.0.poll(dt)
    }

    fn disturb(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        self.0.disturb(device, channel, value)
    }

    // No `preflight` here, on purpose: the default runs, and it sees the
    // manifest and nothing else.
}

/// Run `probe` against a fresh lab (the exact answer) and against a fresh
/// manifest-only wrapper over one (the default answer).
fn both<T>(mut probe: impl FnMut(&mut dyn MhsClient) -> T) -> (T, T) {
    let mut exact = MockMHS::new();
    let mut manifest_only = ManifestOnly(MockMHS::new());
    let exact = probe(&mut exact);
    let manifest_only = probe(&mut manifest_only);
    (exact, manifest_only)
}

// ── Where the default is enough: it agrees with the lab ───────────────

/// Range: both refuse 150 and accept 65 on `bath.setpoint`.
#[test]
fn an_out_of_range_value_is_refused_and_an_in_range_one_accepted_by_both() {
    let (exact, manifest_only) = both(|client| {
        client
            .preflight(&id(THERMAL), "bath.setpoint", f(150.0))
            .unwrap()
    });
    for report in [&exact, &manifest_only] {
        assert!(!report.accepted, "{report:?}");
        assert!(!report.requires_grant);
        assert!(
            report.violations.iter().any(|why| why.contains("range")),
            "the violation must name the range: {report:?}"
        );
    }
    // The lab reports the one reason the device checks first; the default
    // lists every limit the value breaks (range and enforced limit), which
    // is its own contract and not pinned here.
    assert_eq!(exact.violations.len(), 1, "{exact:?}");

    let (exact, manifest_only) = both(|client| {
        client
            .preflight(&id(THERMAL), "bath.setpoint", f(65.0))
            .unwrap()
    });
    let accepted = PreflightReport {
        accepted: true,
        violations: Vec::new(),
        requires_grant: false,
    };
    assert_eq!(exact, accepted);
    assert_eq!(manifest_only, accepted);
}

/// Kind: a string on a number channel is refused by both, and the
/// violation says it is the kind.
#[test]
fn a_value_of_the_wrong_kind_is_refused_by_both() {
    let (exact, manifest_only) = both(|client| {
        client
            .preflight(&id(THERMAL), "bath.setpoint", MhsValue::Str("hot".into()))
            .unwrap()
    });
    for report in [&exact, &manifest_only] {
        assert!(!report.accepted, "{report:?}");
        assert!(
            report
                .violations
                .iter()
                .any(|why| why.contains("channel is Number")),
            "the violation must name the kind: {report:?}"
        );
    }
    assert_eq!(exact.violations.len(), 1, "{exact:?}");

    let (exact, manifest_only) = both(|client| {
        client
            .preflight(&id(THERMAL), "bath.setpoint", MhsValue::Int(65))
            .unwrap()
    });
    for report in [&exact, &manifest_only] {
        assert!(report.accepted, "an integer is a number: {report:?}");
    }
}

/// Grants: a destructive channel is accepted with `requires_grant` by
/// both, with and without a grant held. A grant held does not make the
/// channel any less destructive, so `requires_grant` stays true.
#[test]
fn a_destructive_channel_is_accepted_with_a_grant_required_by_both() {
    let ungranted = both(|client| client.preflight(&id(ARM), "gripper.cmd", f(1.0)).unwrap());
    let granted = both(|client| {
        client.hold_grant(&id(ARM), "gripper.cmd").unwrap();
        client.preflight(&id(ARM), "gripper.cmd", f(1.0)).unwrap()
    });
    for report in [ungranted.0, ungranted.1, granted.0, granted.1] {
        assert!(report.accepted, "{report:?}");
        assert!(report.violations.is_empty(), "{report:?}");
        assert!(report.requires_grant, "{report:?}");
    }
}

/// A preflight is a question, not a grant: after it says "accepted, grant
/// required", the write is still refused until a grant is held.
#[test]
fn a_preflight_does_not_grant_anything() {
    let mut lab = MockMHS::new();
    let report = lab.preflight(&id(ARM), "gripper.cmd", f(1.0)).unwrap();
    assert!(report.accepted && report.requires_grant);
    assert!(matches!(
        lab.write(&id(ARM), "gripper.cmd", f(1.0)),
        Err(MhsError::GrantRequired(_))
    ));
    lab.hold_grant(&id(ARM), "gripper.cmd").unwrap();
    assert!(lab.write(&id(ARM), "gripper.cmd", f(1.0)).is_ok());
}

/// The envelope before the interlock, in a dry run as in a write: an
/// over-range value on a destructive channel is a range violation, not a
/// request for a grant.
#[test]
fn an_out_of_range_write_to_a_destructive_channel_is_a_violation_not_a_grant_request() {
    let (exact, manifest_only) =
        both(|client| client.preflight(&id(ARM), "gripper.cmd", f(5.0)).unwrap());
    for report in [&exact, &manifest_only] {
        assert!(!report.accepted, "{report:?}");
        assert!(
            report.violations.iter().any(|why| why.contains("range")),
            "{report:?}"
        );
    }
}

// ── Where the lab sees more than the manifest ─────────────────────────

/// A difference the two implementations MUST have. The default decides
/// from the manifest, which says nothing about the latch, so on a latched
/// device it still says the value would be accepted — a statement about the
/// manifest, not a promise about the device. The lab runs the device's real
/// check, which refuses everything on a latched device, and answers
/// `Aborted`, exactly as the write behind either transport is refused. A
/// transport that can see its latch overrides the default for this reason.
#[test]
fn a_latched_device_is_aborted_for_the_lab_and_still_accepted_from_the_manifest() {
    let mut lab = MockMHS::new();
    lab.abort(&id(THERMAL), "preflight: estop").unwrap();
    assert!(matches!(
        lab.preflight(&id(THERMAL), "bath.setpoint", f(65.0)),
        Err(MhsError::Aborted(reason)) if reason == "preflight: estop"
    ));
    assert!(matches!(
        lab.write(&id(THERMAL), "bath.setpoint", f(65.0)),
        Err(MhsError::Aborted(_))
    ));

    let mut manifest_only = ManifestOnly(MockMHS::new());
    manifest_only
        .abort(&id(THERMAL), "preflight: estop")
        .unwrap();
    let report = manifest_only
        .preflight(&id(THERMAL), "bath.setpoint", f(65.0))
        .unwrap();
    assert!(
        report.accepted,
        "the manifest cannot see the latch, and says so by being wrong here: {report:?}"
    );
    // ...while the write behind the same wrapper is refused.
    assert!(matches!(
        manifest_only.write(&id(THERMAL), "bath.setpoint", f(65.0)),
        Err(MhsError::Aborted(_))
    ));
}

/// The write rate is honoured exactly as a real write would: a preflight
/// right after a write on a rate-limited channel reports the rate violation.
/// The manifest has no clock and accepts.
#[test]
fn the_write_rate_is_enforced_by_the_lab_and_invisible_to_the_manifest() {
    let mut lab = MockMHS::new();
    lab.write(&id(ARM), "joint1.target", f(10.0)).unwrap();
    let too_soon = lab.preflight(&id(ARM), "joint1.target", f(20.0)).unwrap();
    assert!(!too_soon.accepted, "{too_soon:?}");
    assert_eq!(too_soon.violations.len(), 1, "{too_soon:?}");
    assert!(
        too_soon.violations[0].contains("rate"),
        "{}",
        too_soon.violations[0]
    );
    // The dry run is not a write: it neither uses the window up nor opens
    // it, so the real write at the same instant is refused for the rate —
    // the same reason, the same window.
    assert_eq!(lab.write_count(), 1);
    assert!(matches!(
        lab.write(&id(ARM), "joint1.target", f(20.0)),
        Err(MhsError::SafetyViolation(_, why)) if why.contains("rate")
    ));
    // 10 Hz leaves 0.1 s between writes; once it has passed, the same
    // value is accepted.
    lab.poll(0.2).unwrap();
    assert!(
        lab.preflight(&id(ARM), "joint1.target", f(20.0))
            .unwrap()
            .accepted
    );

    let mut manifest_only = ManifestOnly(MockMHS::new());
    manifest_only
        .write(&id(ARM), "joint1.target", f(10.0))
        .unwrap();
    let blind = manifest_only
        .preflight(&id(ARM), "joint1.target", f(20.0))
        .unwrap();
    assert!(blind.accepted, "the manifest has no clock: {blind:?}");
    assert!(matches!(
        manifest_only.write(&id(ARM), "joint1.target", f(20.0)),
        Err(MhsError::SafetyViolation(_, why)) if why.contains("rate")
    ));
}

/// A dry run touches nothing: no journal entry, no clock, no rate-limit
/// bookkeeping, no state.
#[test]
fn a_preflight_touches_nothing() {
    let mut lab = MockMHS::new();
    lab.write(&id(ARM), "joint1.target", f(10.0)).unwrap();
    let before = (
        lab.journal.len(),
        lab.clock,
        lab.write_count(),
        lab.read_count(),
    );
    // Refused for the rate, refused for the range, accepted with a grant
    // required: none of them may leave a trace.
    lab.preflight(&id(ARM), "joint1.target", f(20.0)).unwrap();
    lab.preflight(&id(THERMAL), "bath.setpoint", f(150.0))
        .unwrap();
    lab.preflight(&id(ARM), "gripper.cmd", f(1.0)).unwrap();
    lab.preflight(&id("mock-arm-99"), "joint1.target", f(20.0))
        .unwrap_err();
    assert_eq!(
        (
            lab.journal.len(),
            lab.clock,
            lab.write_count(),
            lab.read_count()
        ),
        before
    );
    assert_eq!(lab.read(&id(ARM), "joint1.target").unwrap().value, f(10.0));
    assert_eq!(lab.read(&id(ARM), "gripper.cmd").unwrap().value, f(0.0));
}

// ── Where both answer with an error ───────────────────────────────────

/// An unknown device, an unknown channel, a channel that is readable
/// but not writable: `Unknown` from both.
#[test]
fn an_unknown_device_or_channel_is_an_error_from_both() {
    let cases: [(&str, &str, &str); 3] = [
        ("mock-arm-99", "joint1.target", "mock-arm-99"),
        (THERMAL, "no.such.channel", "no.such.channel"),
        (THERMAL, "bath.temperature", "bath.temperature"),
    ];
    for (device, channel, named) in cases {
        let (exact, manifest_only) = both(|client| client.preflight(&id(device), channel, f(65.0)));
        for result in [exact, manifest_only] {
            assert!(
                matches!(&result, Err(MhsError::Unknown(what)) if what.contains(named)),
                "{device}:{channel}: {result:?}"
            );
        }
    }
}

/// NaN, and the infinities with it: a violation from both.
#[test]
fn a_non_finite_number_is_a_violation_from_both() {
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let (exact, manifest_only) = both(|client| {
            client
                .preflight(&id(THERMAL), "bath.setpoint", f(x))
                .unwrap()
        });
        for report in [&exact, &manifest_only] {
            assert!(!report.accepted, "{x}: {report:?}");
            assert!(!report.violations.is_empty(), "{x}: {report:?}");
        }
        // The lab gives the device's own reason, the one a write gets.
        assert!(
            exact.violations[0].contains("NaN and infinities are never values"),
            "{exact:?}"
        );
    }
}

// ── The default on a transport that is not the simulator ──────────────

/// `QuiltDeviceProfile` does not override `preflight`, so the default
/// answers: a boolean on the bool `engine.scram` is accepted with a grant
/// required; a float on it is refused for its kind.
#[test]
fn the_default_answers_for_a_quilt_device_profile() {
    let mut profile = QuiltDeviceProfile::demo("quilt-preflight");
    let scram = profile
        .preflight(&id("quilt-preflight"), "engine.scram", MhsValue::Bool(true))
        .unwrap();
    assert!(scram.accepted, "{scram:?}");
    assert!(scram.requires_grant, "{scram:?}");
    assert!(scram.violations.is_empty(), "{scram:?}");

    let wrong_kind = profile
        .preflight(&id("quilt-preflight"), "engine.scram", f(1.0))
        .unwrap();
    assert!(!wrong_kind.accepted, "{wrong_kind:?}");
    assert!(
        wrong_kind
            .violations
            .iter()
            .any(|why| why.contains("channel is Bool")),
        "{wrong_kind:?}"
    );

    // The same through a sheet whose IO cell is ranged.
    let throttle = profile
        .preflight(&id("quilt-preflight"), "engine.throttle", f(150.0))
        .unwrap();
    assert!(!throttle.accepted && !throttle.requires_grant);

    assert!(matches!(
        profile.preflight(
            &id("some-other-device"),
            "engine.scram",
            MhsValue::Bool(true)
        ),
        Err(MhsError::Unknown(_))
    ));
}

// ── The property the override exists for ──────────────────────────────

/// The lab's verdict is what the write is told. For every case, with and
/// without a grant held: `accepted` means the write lands; a refusal
/// carries the write's own reason; `requires_grant` without a grant is the
/// write's `GrantRequired`; an error from the dry run is the write's error.
#[test]
fn the_labs_preflight_is_exactly_what_the_write_is_told() {
    let cases: Vec<(&str, &str, MhsValue)> = vec![
        // range and limit
        (THERMAL, "bath.setpoint", f(65.0)),
        (THERMAL, "bath.setpoint", MhsValue::Int(65)),
        (THERMAL, "bath.setpoint", f(100.0)),
        (THERMAL, "bath.setpoint", f(100.5)),
        (THERMAL, "bath.setpoint", f(-1.0)),
        (THERMAL, "bath.setpoint", f(150.0)),
        // kind
        (THERMAL, "bath.setpoint", MhsValue::Str("hot".into())),
        (THERMAL, "bath.setpoint", MhsValue::Bool(true)),
        (THERMAL, "bath.setpoint", MhsValue::Null),
        // non-finite
        (THERMAL, "bath.setpoint", f(f64::NAN)),
        (THERMAL, "bath.setpoint", f(f64::INFINITY)),
        (THERMAL, "bath.setpoint", f(f64::NEG_INFINITY)),
        // a symmetric range, at both bounds and just past one
        (ARM, "joint1.target", f(90.0)),
        (ARM, "joint1.target", f(-90.0)),
        (ARM, "joint1.target", f(90.5)),
        (ARM, "joint1.target", f(-91.0)),
        (ARM, "joint1.target", MhsValue::Int(-90)),
        // destructive
        (ARM, "gripper.cmd", f(1.0)),
        (ARM, "gripper.cmd", f(0.5)),
        (ARM, "gripper.cmd", f(1.5)),
        (ARM, "gripper.cmd", MhsValue::Bool(true)),
        // an enum channel: by index it is ranged, by name it is not
        (PLATE, "plate.holder", MhsValue::Int(2)),
        (PLATE, "plate.holder", MhsValue::Int(3)),
        (PLATE, "plate.holder", MhsValue::Str("source".into())),
        (PLATE, "plate.holder", MhsValue::Bool(false)),
        (PLATE, "pipette.volume_ul_target", f(150.0)),
        (PLATE, "pipette.volume_ul_target", f(250.0)),
        // readable, not writable
        (THERMAL, "bath.temperature", f(65.0)),
    ];

    for (device, channel, value) in cases {
        for granted in [false, true] {
            let value = value.clone();
            let mut lab = MockMHS::new();
            if granted {
                lab.hold_grant(&id(device), channel).unwrap();
            }
            let label = format!("{device}:{channel} = {value:?}, grant held: {granted}");
            let verdict = lab.preflight(&id(device), channel, value.clone());
            let written = lab.write(&id(device), channel, value);
            match (verdict, written) {
                (Ok(report), written) => match (report.accepted, report.requires_grant, &written) {
                    (true, false, Ok(_)) => {}
                    (true, true, Err(MhsError::GrantRequired(_))) if !granted => {}
                    (true, true, Ok(_)) if granted => {}
                    (false, _, Err(MhsError::SafetyViolation(_, why))) => {
                        assert_eq!(report.violations, vec![why.clone()], "{label}")
                    }
                    (false, _, Err(MhsError::BadValue(why))) => {
                        assert_eq!(report.violations, vec![why.clone()], "{label}")
                    }
                    _ => panic!("{label}: preflight said {report:?}, the write said {written:?}"),
                },
                (Err(asked), written) => {
                    assert_eq!(
                        written.as_ref().err(),
                        Some(&asked),
                        "{label}: the dry run and the write must refuse alike"
                    );
                }
            }
        }
    }
}

/// A boxed lab keeps the override: the box forwards `preflight` to the
/// transport inside it rather than falling back to the default.
#[test]
fn a_boxed_lab_keeps_its_exact_preflight() {
    let mut boxed: Box<dyn MhsClient> = Box::new(MockMHS::new());
    boxed.write(&id(ARM), "joint1.target", f(10.0)).unwrap();
    let too_soon = boxed.preflight(&id(ARM), "joint1.target", f(20.0)).unwrap();
    assert!(
        !too_soon.accepted,
        "the box must reach the lab's check: {too_soon:?}"
    );
    boxed.abort(&id(THERMAL), "preflight: estop").unwrap();
    assert!(matches!(
        boxed.preflight(&id(THERMAL), "bath.setpoint", f(65.0)),
        Err(MhsError::Aborted(_))
    ));
}
