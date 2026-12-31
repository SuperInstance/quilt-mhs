//! The simulator (`mhs::sim`), pinned from outside the crate. The mock
//! lab is now one configuration of it, so first: the standard lab IS the
//! mock, unchanged, and `MockMHS` still names it. Then what a device
//! built by hand must get right before anything is served — a validated
//! manifest, state the manifest describes, lag pairs that make sense —
//! and what it does afterwards: start parked, relax toward its source,
//! park where an estop should leave it, and pass the same conformance
//! suite the mock passes.

use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::conformance::{all_pass, report, run_conformance};
use quilt_mhs::mhs::mock::{
    mock_arm, mock_arm_state, mock_incubator, mock_incubator_state, mock_laser, mock_laser_state,
    mock_thermal, mock_thermal_state, JournalEntry, MockMHS,
};
use quilt_mhs::mhs::sim::{Lab, SimDevice};
use quilt_mhs::mhs::types::*;
use std::collections::BTreeMap;

const SIX: [&str; 6] = [
    "mock-arm-01",
    "mock-incubator-01",
    "mock-laser-01",
    "mock-microscope-01",
    "mock-plate-handler-01",
    "mock-thermal-01",
];

fn f(x: f64) -> MhsValue {
    MhsValue::Float(x)
}

fn state(pairs: &[(&str, f64)]) -> BTreeMap<String, MhsValue> {
    pairs.iter().map(|(k, v)| (k.to_string(), f(*v))).collect()
}

// ── 1. The standard lab is the mock lab ────────────────────────────────

#[test]
fn the_standard_lab_is_the_six_device_mock_in_name_order() {
    let mut lab = Lab::new();
    let ids: Vec<String> = SIX.iter().map(|s| s.to_string()).collect();
    assert_eq!(lab.discover().unwrap(), ids);
    assert!(lab.journal.is_empty(), "a fresh lab journals nothing");
    assert_eq!(lab.clock, 0.0);
    assert_eq!(lab.write_count(), 0);
    assert_eq!(lab.read_count(), 0);
    for id in &ids {
        let dev = lab.device(id).expect("every discovered device is hosted");
        assert_eq!(dev.manifest().validate(), Ok(()), "{id}");
        assert!(!dev.is_latched());
        assert_eq!(dev.latch_reason(), None);
    }
    assert!(lab.device(&"mock-arm-99".to_string()).is_none());
}

/// `MockMHS` is a name for `Lab`: the same value under either name, with
/// the same behaviour the mock always had.
#[test]
fn mock_mhs_is_still_the_lab_under_its_old_name() {
    let mut as_mock: MockMHS = Lab::new();
    let mut as_lab: Lab = MockMHS::new();
    let mut by_default = MockMHS::default();
    assert_eq!(as_mock.discover().unwrap(), as_lab.discover().unwrap());
    assert_eq!(by_default.discover().unwrap(), as_lab.discover().unwrap());

    let mut m: MockMHS = Lab::new();
    let bath = "mock-thermal-01".to_string();
    m.write(&bath, "bath.setpoint", f(80.0)).unwrap();
    // No tick, no motion: the setpoint lands at once, the bath only follows
    // when time passes.
    assert_eq!(m.read(&bath, "bath.temperature").unwrap().value, f(22.0));
    m.tick(20.0).unwrap(); // one time constant
    let temperature = m.read(&bath, "bath.temperature").unwrap().value;
    let expected = 22.0 + (80.0 - 22.0) * (1.0 - (-1.0f64).exp());
    assert!(
        (temperature.as_f64().unwrap() - expected).abs() < 1e-9,
        "{temperature:?} vs {expected}"
    );
    assert_eq!(m.write_count(), 1);
    assert_eq!(m.read_count(), 2);
    assert!(matches!(m.journal.last(), Some(JournalEntry::Read { .. })));
}

// ── 2. What SimDevice::new refuses ─────────────────────────────────────

#[test]
fn an_invalid_manifest_is_refused_before_anything_is_served() {
    let mut m = mock_thermal();
    m.transport = String::new();
    let e = SimDevice::new(m, mock_thermal_state()).unwrap_err();
    assert_eq!(
        e,
        MhsError::Transport("invalid manifest: transport is empty".into())
    );

    // A writable number channel with no bound is the one omission that is
    // unsafe by default: refused the same way.
    let mut m = mock_thermal();
    m.writable[1].range = None;
    m.safety.channel_limits.remove("pump.duty");
    let e = SimDevice::new(m, mock_thermal_state()).unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(s) if s.starts_with("invalid manifest: ") && s.contains("pump.duty")),
        "{e:?}"
    );
}

#[test]
fn a_state_key_that_is_not_a_channel_is_refused() {
    let mut st = mock_thermal_state();
    st.insert("bath.temp".to_string(), f(22.0));
    let e = SimDevice::new(mock_thermal(), st).unwrap_err();
    assert!(
        matches!(&e, MhsError::BadValue(s) if s == "state key 'bath.temp' is not a channel of mock-thermal-01"),
        "{e:?}"
    );
}

#[test]
fn a_state_value_of_the_wrong_kind_is_refused() {
    let mut st = mock_thermal_state();
    st.insert("bath.setpoint".to_string(), MhsValue::Str("hot".into()));
    let e = SimDevice::new(mock_thermal(), st).unwrap_err();
    assert!(
        matches!(&e, MhsError::BadValue(s) if s.contains("bath.setpoint") && s.contains("channel is Number, got Str(\"hot\")")),
        "{e:?}"
    );
}

#[test]
fn a_non_finite_state_value_is_refused() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut st = mock_thermal_state();
        st.insert("bath.setpoint".to_string(), f(bad));
        let e = SimDevice::new(mock_thermal(), st).unwrap_err();
        assert!(
            matches!(&e, MhsError::BadValue(s) if s.contains("NaN and infinities are never values")),
            "{bad}: {e:?}"
        );
    }
}

#[test]
fn a_lag_pair_with_a_bad_tau_or_a_missing_endpoint_is_refused() {
    for tau in [f64::NAN, 0.0, -1.0, f64::INFINITY] {
        let e = SimDevice::new(mock_arm(), mock_arm_state())
            .unwrap()
            .with_lag("joint1.angle", "joint1.target", tau)
            .unwrap_err();
        assert!(
            matches!(&e, MhsError::BadValue(s) if s.starts_with("lag.tau_s must be a finite positive number")),
            "{tau}: {e:?}"
        );
    }
    let e = SimDevice::new(mock_arm(), mock_arm_state())
        .unwrap()
        .with_lag("joint1.angles", "joint1.target", 0.6)
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::BadValue(s) if s == "lag.actual 'joint1.angles' is not a channel of mock-arm-01"),
        "{e:?}"
    );
    let e = SimDevice::new(mock_arm(), mock_arm_state())
        .unwrap()
        .with_lag("joint1.angle", "joint1.goal", 0.6)
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::BadValue(s) if s == "lag.source 'joint1.goal' is not a channel of mock-arm-01"),
        "{e:?}"
    );
    // Declared, but not a number channel: the relaxation writes a number.
    let mut m = mock_thermal();
    m.readable.push(Channel {
        name: "bath.label".into(),
        kind: ChannelKind::Text,
        ..Default::default()
    });
    let e = SimDevice::new(m, mock_thermal_state())
        .unwrap()
        .with_lag("bath.label", "bath.setpoint", 1.0)
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::BadValue(s) if s.contains("lag.actual 'bath.label' is a Text channel")),
        "{e:?}"
    );
}

// ── 3. A device starts parked ──────────────────────────────────────────

/// A minimal one-axis device: `actual` is readable, `target` writable,
/// both over `range`.
fn axis(id: &str, range: (f64, f64), kind: ChannelKind) -> DeviceManifest {
    let channel = |name: &str, writable: bool| Channel {
        name: name.into(),
        unit: Some("u".into()),
        writable,
        range: Some(range),
        kind,
        ..Default::default()
    };
    let mut limits = BTreeMap::new();
    limits.insert("axis.target".to_string(), range);
    DeviceManifest {
        device_id: id.into(),
        model: "Axis".into(),
        firmware: "0".into(),
        tags: vec![],
        readable: vec![channel("axis.actual", false)],
        writable: vec![channel("axis.target", true)],
        safety: SafetyEnvelope {
            channel_limits: limits,
            max_write_rate_hz: BTreeMap::new(),
            destructive_requires_grant: true,
            abort_supported: true,
        },
        transport: "bench".into(),
    }
}

#[test]
fn a_ranged_writable_with_no_initial_state_starts_at_its_park_value() {
    // Symmetric range: zero is rest, the negative limit is an extreme.
    let dev = SimDevice::new(
        axis("sym", (-90.0, 90.0), ChannelKind::Number),
        BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(dev.value("axis.target"), Some(&f(0.0)));
    // Zero-anchored range: there is no zero to rest at, so the floor.
    let dev = SimDevice::new(
        axis("anchored", (10.0, 100.0), ChannelKind::Number),
        BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(dev.value("axis.target"), Some(&f(10.0)));
    // A readable channel is never parked: with no value it reads Null.
    assert_eq!(dev.value("axis.actual"), None);
    assert_eq!(
        dev.sample("axis.actual", 0.0).unwrap().value,
        MhsValue::Null
    );

    // An enum channel parks at the index, which is the form its kind
    // accepts — never at a Float no command could write to it.
    let dev = SimDevice::new(
        axis("enum-sym", (0.0, 2.0), ChannelKind::Enum),
        BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(dev.value("axis.target"), Some(&MhsValue::Int(0)));
    let dev = SimDevice::new(
        axis("enum-anchored", (1.0, 3.0), ChannelKind::Enum),
        BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(dev.value("axis.target"), Some(&MhsValue::Int(1)));

    // An explicit state wins over the park value.
    let dev = SimDevice::new(
        axis("anchored", (10.0, 100.0), ChannelKind::Number),
        state(&[("axis.target", 42.0)]),
    )
    .unwrap();
    assert_eq!(dev.value("axis.target"), Some(&f(42.0)));
}

#[test]
fn the_incubator_humidity_setpoint_is_parked_when_left_out_of_the_state() {
    let mut st = mock_incubator_state();
    st.remove("chamber.humidity_setpoint");
    let dev = SimDevice::new(mock_incubator(), st).unwrap();
    assert_eq!(
        dev.value("chamber.humidity_setpoint"),
        Some(&f(60.0)),
        "60..100 parks at its floor"
    );
    // The shipped state names it, so the standard lab starts with every
    // setpoint equal to its measurement and nothing moves on its own.
    let mut lab = Lab::new();
    assert_eq!(
        lab.read(
            &"mock-incubator-01".to_string(),
            "chamber.humidity_setpoint"
        )
        .unwrap()
        .value,
        f(95.0)
    );
    lab.tick(600.0).unwrap();
    assert_eq!(
        lab.read(&"mock-incubator-01".to_string(), "chamber.humidity")
            .unwrap()
            .value,
        f(95.0),
        "with setpoint == measurement the humidity holds"
    );
}

// ── 4. Devices built by hand: relax, park, pass conformance ────────────

fn channel(name: &str, unit: &str, writable: bool, range: (f64, f64)) -> Channel {
    Channel {
        name: name.into(),
        unit: Some(unit.into()),
        writable,
        range: Some(range),
        ..Default::default()
    }
}

/// A heater whose range starts away from zero: it parks at its floor.
fn heater() -> SimDevice {
    let mut limits = BTreeMap::new();
    limits.insert("heater.setpoint".to_string(), (10.0, 100.0));
    let manifest = DeviceManifest {
        device_id: "bench-heater".into(),
        model: "Bench Heater".into(),
        firmware: "0".into(),
        tags: vec![],
        readable: vec![channel("heater.temperature", "degC", false, (10.0, 100.0))],
        writable: vec![channel("heater.setpoint", "degC", true, (10.0, 100.0))],
        safety: SafetyEnvelope {
            channel_limits: limits,
            max_write_rate_hz: BTreeMap::new(),
            destructive_requires_grant: true,
            abort_supported: true,
        },
        transport: "bench".into(),
    };
    SimDevice::new(
        manifest,
        state(&[("heater.temperature", 22.0), ("heater.setpoint", 22.0)]),
    )
    .unwrap()
    .with_lag("heater.temperature", "heater.setpoint", 20.0)
    .unwrap()
}

/// A joint over a symmetric range, limited to 10 commands per second: it
/// parks at zero.
fn joint() -> SimDevice {
    let mut limits = BTreeMap::new();
    limits.insert("joint.target".to_string(), (-90.0, 90.0));
    let mut rates = BTreeMap::new();
    rates.insert("joint.target".to_string(), 10.0);
    let manifest = DeviceManifest {
        device_id: "bench-joint".into(),
        model: "Bench Joint".into(),
        firmware: "0".into(),
        tags: vec![],
        readable: vec![channel("joint.angle", "deg", false, (-90.0, 90.0))],
        writable: vec![channel("joint.target", "deg", true, (-90.0, 90.0))],
        safety: SafetyEnvelope {
            channel_limits: limits,
            max_write_rate_hz: rates,
            destructive_requires_grant: true,
            abort_supported: true,
        },
        transport: "bench".into(),
    };
    SimDevice::new(
        manifest,
        state(&[("joint.angle", 0.0), ("joint.target", 0.0)]),
    )
    .unwrap()
    .with_lag("joint.angle", "joint.target", 0.6)
    .unwrap()
}

fn bench() -> Lab {
    Lab::from_devices(vec![heater(), joint()]).unwrap()
}

fn relaxed(cur: f64, goal: f64, dt: f64, tau: f64) -> f64 {
    cur + (goal - cur) * (1.0 - (-dt / tau).exp())
}

fn num(lab: &mut Lab, device: &str, channel: &str) -> f64 {
    lab.read(&device.to_string(), channel)
        .unwrap()
        .value
        .as_f64()
        .unwrap()
}

#[test]
fn an_empty_lab_with_builder_devices_relaxes_on_tick_and_parks_on_abort() {
    assert!(Lab::empty().discover().unwrap().is_empty());

    let mut lab = bench();
    assert_eq!(
        lab.discover().unwrap(),
        vec!["bench-heater".to_string(), "bench-joint".to_string()]
    );

    // Nothing moves until the loop is stepped.
    lab.write(&"bench-heater".to_string(), "heater.setpoint", f(80.0))
        .unwrap();
    lab.write(&"bench-joint".to_string(), "joint.target", f(45.0))
        .unwrap();
    assert_eq!(num(&mut lab, "bench-heater", "heater.temperature"), 22.0);
    assert_eq!(num(&mut lab, "bench-joint", "joint.angle"), 0.0);

    lab.tick(1.0).unwrap();
    let temperature = num(&mut lab, "bench-heater", "heater.temperature");
    let angle = num(&mut lab, "bench-joint", "joint.angle");
    assert!(
        (temperature - relaxed(22.0, 80.0, 1.0, 20.0)).abs() < 1e-9,
        "{temperature}"
    );
    assert!(
        (angle - relaxed(0.0, 45.0, 1.0, 0.6)).abs() < 1e-9,
        "{angle}"
    );
    assert!(temperature > 22.0 && temperature < 80.0);
    assert!(angle > 0.0 && angle < 45.0);

    // A refused tick moves neither the clock nor a channel.
    let before = temperature;
    assert_eq!(lab.tick(f64::NAN), Err(MhsError::NotMonotonic));
    assert_eq!(num(&mut lab, "bench-heater", "heater.temperature"), before);

    // Abort parks: the joint rests at zero — not driven to -90° — and the
    // heater goes to its floor, not to zero (which is outside its range).
    lab.abort(&"bench-joint".to_string(), "estop").unwrap();
    lab.abort(&"bench-heater".to_string(), "estop").unwrap();
    assert_eq!(num(&mut lab, "bench-joint", "joint.target"), 0.0);
    assert_eq!(num(&mut lab, "bench-heater", "heater.setpoint"), 10.0);
    // … and the physics follows the parked targets: the joint is home in
    // a few time constants, the bath is still on its way down.
    lab.tick(100.0).unwrap();
    let settled = num(&mut lab, "bench-joint", "joint.angle");
    assert!(
        (settled - relaxed(angle, 0.0, 100.0, 0.6)).abs() < 1e-9,
        "{settled}"
    );
    let cooled = num(&mut lab, "bench-heater", "heater.temperature");
    assert!(
        (cooled - relaxed(temperature, 10.0, 100.0, 20.0)).abs() < 1e-9,
        "{cooled}"
    );
    assert!(cooled > 10.0 && cooled < temperature);

    // Latched, with the operator's reason, until cleared; the clear does
    // not un-park.
    let dev = lab.device(&"bench-joint".to_string()).unwrap();
    assert!(dev.is_latched());
    assert_eq!(dev.latch_reason(), Some("estop"));
    assert!(matches!(
        lab.write(&"bench-joint".to_string(), "joint.target", f(5.0)),
        Err(MhsError::Aborted(_))
    ));
    lab.clear_abort(&"bench-joint".to_string()).unwrap();
    assert!(!lab.device(&"bench-joint".to_string()).unwrap().is_latched());
    assert_eq!(num(&mut lab, "bench-joint", "joint.target"), 0.0);
}

#[test]
fn a_lab_of_builder_devices_passes_conformance() {
    let results = run_conformance(&mut bench());
    assert!(all_pass(&results), "{}", report(&results));
    // What it cannot exercise it says so: no destructive channel, so the
    // grant check skips with its reason rather than passing.
    for r in results.iter().filter(|r| !r.passed) {
        assert!(
            r.skipped && !r.detail.trim().is_empty(),
            "{}",
            report(&results)
        );
    }
    let c15 = results.iter().find(|r| r.id == "C15").expect("C15 ran");
    assert!(
        c15.passed && c15.detail.contains("bench-joint:joint.target"),
        "{}",
        c15.detail
    );
}

/// A report in which nothing ran is not a pass: an empty lab has nothing
/// to test and the suite says so.
#[test]
fn conformance_on_an_empty_lab_is_not_a_pass() {
    let results = run_conformance(&mut Lab::empty());
    assert!(!all_pass(&results), "{}", report(&results));
}

/// The operator-side surface of a device reached through the lab: it
/// bypasses the envelope but not the channel's kind, and it does not
/// journal — `disturb` is the journaling route.
#[test]
fn device_mut_reaches_the_operator_side_of_a_device() {
    let mut lab = bench();
    let joint = "bench-joint".to_string();
    {
        let dev = lab.device_mut(&joint).unwrap();
        dev.set_state("joint.angle", f(250.0)).unwrap(); // outside the range: physics
        assert!(matches!(
            dev.set_state("joint.angle", MhsValue::Str("sideways".into())),
            Err(MhsError::BadValue(_))
        ));
        assert!(matches!(
            dev.set_state("joint.torque", f(1.0)),
            Err(MhsError::Unknown(_))
        ));
        assert_eq!(dev.value("joint.angle"), Some(&f(250.0)));
        dev.step(1.0); // toward the parked target (0): 250 → 250·e^(-1/0.6)
    }
    assert!(lab.journal.is_empty(), "set_state and step journal nothing");
    assert_eq!(lab.write_count(), 0);
    let angle = num(&mut lab, "bench-joint", "joint.angle");
    assert!(
        (angle - 250.0 * (-1.0f64 / 0.6).exp()).abs() < 1e-9,
        "{angle}"
    );
    assert!(matches!(
        lab.journal.as_slice(),
        [JournalEntry::Read { .. }]
    ));

    // `enforce` is the exact rule the lab applies, reusable on its own.
    let dev = lab.device(&joint).unwrap().clone();
    assert!(matches!(
        dev.enforce("joint.target", &f(180.0), 0.0, false),
        Err(MhsError::SafetyViolation(..))
    ));
    assert!(matches!(
        dev.enforce("joint.angle", &f(1.0), 0.0, false),
        Err(MhsError::Unknown(_))
    ));
    assert_eq!(dev.enforce("joint.target", &f(0.0), 0.0, false), Ok(()));
}

// ── 5. One id, one device ──────────────────────────────────────────────

#[test]
fn two_devices_with_one_id_are_refused() {
    let a = SimDevice::new(mock_thermal(), mock_thermal_state()).unwrap();
    let b = SimDevice::new(mock_thermal(), mock_thermal_state()).unwrap();
    let e = Lab::from_devices(vec![a, b.clone()]).unwrap_err();
    assert_eq!(
        e,
        MhsError::BadValue("duplicate device id 'mock-thermal-01'".into())
    );

    let mut lab = Lab::from_devices(vec![
        SimDevice::new(mock_laser(), mock_laser_state()).unwrap(),
        b,
    ])
    .unwrap();
    assert_eq!(lab.discover().unwrap().len(), 2);
    let e = lab
        .add_device(SimDevice::new(mock_thermal(), mock_thermal_state()).unwrap())
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::BadValue(s) if s == "duplicate device id 'mock-thermal-01'"),
        "{e:?}"
    );
    // The lab is exactly as it was.
    assert_eq!(lab.discover().unwrap().len(), 2);
    assert!(lab.journal.is_empty());
    assert_eq!(
        lab.device(&"mock-laser-01".to_string())
            .unwrap()
            .value("piezo.voltage"),
        Some(&f(75.0))
    );
}
