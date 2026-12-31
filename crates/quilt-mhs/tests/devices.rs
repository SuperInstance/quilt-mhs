//! Phase 215 — Tests for the 3 new canonical devices: incubator, microscope,
//! plate-handler. All derived from the MHS-SPEC-WATCH.md F16 partner list
//! and the device-cookbook.md pattern.

use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::mock::{
    mock_incubator, mock_incubator_state, mock_microscope, mock_microscope_state,
    mock_plate_handler_state, MockMHS,
};
use quilt_mhs::mhs::types::*;

// ── incubator (Thermo Fisher Heracell VIOS-class) ────────────────────

#[test]
fn incubator_manifest_is_well_formed() {
    let m = mock_incubator();
    assert_eq!(m.device_id, "mock-incubator-01");
    assert!(!m.tags.is_empty(), "incubator needs natural-language tags");
    // door.lock is destructive (per tag: unlatching mid-experiment collapses gas)
    let door = m.writable.iter().find(|c| c.name == "door.lock").unwrap();
    assert!(door.destructive, "door.lock must be destructive");
    // CO2 setpoint 0..20
    let co2 = m.safety.channel_limits.get("chamber.co2_setpoint").unwrap();
    assert_eq!(*co2, (0.0, 20.0));
}

#[test]
fn incubator_door_requires_grant() {
    let mut m = MockMHS::new();
    // default grant_required = true
    let e = m
        .write(
            &"mock-incubator-01".into(),
            "door.lock",
            MhsValue::Float(1.0),
        )
        .unwrap_err();
    assert!(
        matches!(e, MhsError::GrantRequired(_)),
        "expected GrantRequired, got {e:?}"
    );
    m.hold_grant(&"mock-incubator-01".into(), "door.lock")
        .unwrap();
    m.write(
        &"mock-incubator-01".into(),
        "door.lock",
        MhsValue::Float(1.0),
    )
    .unwrap();
}

#[test]
fn incubator_thermal_relaxes_toward_setpoint() {
    let mut m = MockMHS::new();
    // chamber starts at 37.0; drive to 40.0 and tick.
    m.write(
        &"mock-incubator-01".into(),
        "chamber.setpoint",
        MhsValue::Float(40.0),
    )
    .unwrap();
    let before = m
        .read(&"mock-incubator-01".into(), "chamber.temperature")
        .unwrap();
    m.tick(30.0).unwrap(); // 30s
    let after = m
        .read(&"mock-incubator-01".into(), "chamber.temperature")
        .unwrap();
    let bf = before.value.as_f64().unwrap();
    let af = after.value.as_f64().unwrap();
    assert!(
        (37.0..=40.0).contains(&bf) && (bf..=40.0).contains(&af),
        "relaxation toward setpoint: {bf} -> {af}"
    );
    assert!(
        af > bf,
        "after tick, temperature must increase toward setpoint: bf={bf} af={af}"
    );
}

#[test]
fn incubator_out_of_range_rejected() {
    let mut m = MockMHS::new();
    // setpoint > 50 °C is out of declared range
    let e = m
        .write(
            &"mock-incubator-01".into(),
            "chamber.setpoint",
            MhsValue::Float(75.0),
        )
        .unwrap_err();
    assert!(
        matches!(e, MhsError::SafetyViolation(..)),
        "expected SafetyViolation, got {e:?}"
    );
}

// ── microscope (Zeiss Axio Observer 7 + Hamamatsu ORCA-Flash 4.0) ────

#[test]
fn microscope_manifest_lists_camera_and_stage() {
    let m = mock_microscope();
    let names: Vec<&str> = m.writable.iter().map(|c| c.name.as_str()).collect();
    assert!(
        names.contains(&"stage.x_target") && names.contains(&"stage.y_target"),
        "XY stage targets must be writable: {names:?}"
    );
    assert!(
        names.contains(&"camera.exposure_ms") && names.contains(&"camera.gain"),
        "camera controls must be writable: {names:?}"
    );
    // camera.intensity is the only readable feedback
    let reads: Vec<&str> = m.readable.iter().map(|c| c.name.as_str()).collect();
    assert!(
        reads.contains(&"camera.intensity"),
        "intensity feedback missing: {reads:?}"
    );
}

#[test]
fn microscope_stage_relaxes_quickly() {
    let mut m = MockMHS::new();
    m.write(
        &"mock-microscope-01".into(),
        "stage.x_target",
        MhsValue::Float(10.0),
    )
    .unwrap();
    m.tick(0.5).unwrap(); // 0.5 s; τ=50ms so should reach ~63% in 50ms, ~99% in 500ms
    let after = m.read(&"mock-microscope-01".into(), "stage.x").unwrap();
    let af = after.value.as_f64().unwrap();
    assert!(
        af > 9.0,
        "after 0.5s stage should be very near target: got {af}"
    );
}

// ── plate-handler (Tecan Fluent-class) ──────────────────────────────

#[test]
fn plate_handler_overvolume_rejected() {
    let mut m = MockMHS::new();
    // 250 µL > 200 µL max — well overflow
    let e = m
        .write(
            &"mock-plate-handler-01".into(),
            "pipette.volume_ul_target",
            MhsValue::Float(250.0),
        )
        .unwrap_err();
    assert!(
        matches!(e, MhsError::SafetyViolation(..)),
        "expected SafetyViolation, got {e:?}"
    );
}

#[test]
fn plate_handler_volume_under_grant_works() {
    let mut m = MockMHS::new();
    m.hold_grant(&"mock-plate-handler-01".into(), "pipette.volume_ul_target")
        .unwrap();
    // the write echoes the commanded target immediately…
    let echoed = m
        .write(
            &"mock-plate-handler-01".into(),
            "pipette.volume_ul_target",
            MhsValue::Float(150.0),
        )
        .unwrap();
    assert_eq!(echoed.value, MhsValue::Float(150.0));
    // …but the plunger is a physical thing: the *actual* volume lags the
    // target (τ = 0.5 s) and only moves when the machine is ticked.
    let before = m
        .read(&"mock-plate-handler-01".into(), "pipette.volume_ul")
        .unwrap();
    assert_eq!(before.value.as_f64().unwrap(), 0.0, "no tick, no motion");
    m.tick(5.0).unwrap();
    let after = m
        .read(&"mock-plate-handler-01".into(), "pipette.volume_ul")
        .unwrap();
    let af = after.value.as_f64().unwrap();
    assert!(
        (149.0..=150.0).contains(&af),
        "after 5 s (10 τ) the volume should be at the target: got {af}"
    );
}

// The envelope is checked BEFORE the interlock: an out-of-limit value on a
// destructive channel is a SafetyViolation, not a GrantRequired — otherwise
// an agent would fetch a grant only to be rejected again.
#[test]
fn envelope_violation_is_reported_before_grant_check() {
    let mut m = MockMHS::new();
    let e = m
        .write(
            &"mock-arm-01".into(),
            "gripper.cmd",
            MhsValue::Float(5.0), // range is 0..1, channel is destructive, no grant held
        )
        .unwrap_err();
    assert!(
        matches!(e, MhsError::SafetyViolation(..)),
        "envelope must win over grant: {e:?}"
    );
    // and with a grant held, an in-range destructive write still works
    m.hold_grant(&"mock-arm-01".into(), "gripper.cmd").unwrap();
    m.write(&"mock-arm-01".into(), "gripper.cmd", MhsValue::Float(1.0))
        .unwrap();
}

// A channel that declares a range or a limit is numeric. A device that
// accepts `Str("hot")` as a setpoint has no envelope at all.
#[test]
fn numeric_channels_reject_non_numeric_values() {
    let mut m = MockMHS::new();
    for bad in [
        MhsValue::Str("hot".into()),
        MhsValue::Bool(true),
        MhsValue::Null,
        MhsValue::Float(f64::NAN),
        MhsValue::Float(f64::INFINITY),
    ] {
        let e = m
            .write(&"mock-thermal-01".into(), "bath.setpoint", bad.clone())
            .unwrap_err();
        assert!(
            matches!(e, MhsError::BadValue(_)),
            "{bad:?} must be a BadValue on a numeric channel, got {e:?}"
        );
    }
    // state untouched
    let t = m.read(&"mock-thermal-01".into(), "bath.setpoint").unwrap();
    assert_eq!(t.value, MhsValue::Float(22.0));
    // an Int is a perfectly good number
    m.write(
        &"mock-thermal-01".into(),
        "bath.setpoint",
        MhsValue::Int(65),
    )
    .unwrap();
}

// NaN must never reach a clock: `NaN <= 0.0` is false, so a naive guard
// would let it through and poison every later timestamp.
#[test]
fn non_finite_tick_is_refused_by_every_clock() {
    let mut m = MockMHS::new();
    assert!(matches!(m.tick(f64::NAN), Err(MhsError::NotMonotonic)));
    assert!(matches!(m.tick(f64::INFINITY), Err(MhsError::NotMonotonic)));
    assert_eq!(m.clock, 0.0, "refused tick must not move the clock");

    let mut a = quilt_mhs::QuiltMhsAdapter::new(MockMHS::new());
    assert!(matches!(a.tick(f64::NAN), Err(MhsError::NotMonotonic)));
    assert_eq!(a.clock, 0.0);

    let mut s = quilt_mhs::SheetRuntime::new();
    assert!(matches!(s.tick(f64::NAN), Err(MhsError::NotMonotonic)));
    assert_eq!(s.clock, 0.0);
}

#[test]
fn plate_handler_xyz_axes_advance_independently() {
    let mut m = MockMHS::new();
    m.write(
        &"mock-plate-handler-01".into(),
        "arm.x_target",
        MhsValue::Float(100.0),
    )
    .unwrap();
    m.write(
        &"mock-plate-handler-01".into(),
        "arm.y_target",
        MhsValue::Float(50.0),
    )
    .unwrap();
    m.tick(0.5).unwrap();
    let x = m
        .read(&"mock-plate-handler-01".into(), "arm.x")
        .unwrap()
        .value
        .as_f64()
        .unwrap();
    let y = m
        .read(&"mock-plate-handler-01".into(), "arm.y")
        .unwrap()
        .value
        .as_f64()
        .unwrap();
    assert!(
        x > 50.0 && y > 25.0,
        "both axes must approach their targets: x={x} y={y}"
    );
}

// ── Test helpers exported (state constructors) are reachable ────────

#[test]
fn all_three_new_devices_expose_valid_state_maps() {
    // Just a smoke test that the state functions are reachable & well-formed
    let _ = mock_incubator_state();
    let _ = mock_microscope_state();
    let _ = mock_plate_handler_state();
}

// ── laser (QuEra-class Rydberg, F12) ─────────────────────────────────

use quilt_mhs::mhs::mock::{mock_laser, mock_laser_state};

#[test]
fn laser_press_citation_is_in_tags() {
    let m = mock_laser();
    let joined = m.tags.join(" ");
    assert!(
        joined.contains("99.3"),
        "F12 citation must be in tags: {joined}"
    );
    assert!(
        joined.contains("QuEra"),
        "F12 partner name must be in tags: {joined}"
    );
}

#[test]
fn laser_piezo_relaxes_fast() {
    let mut m = MockMHS::new();
    m.write(
        &"mock-laser-01".into(),
        "piezo.target",
        MhsValue::Float(120.0),
    )
    .unwrap();
    m.tick(0.1).unwrap(); // 100 ms; τ=20ms so should be ~99% there
    let v = m
        .read(&"mock-laser-01".into(), "piezo.voltage")
        .unwrap()
        .value
        .as_f64()
        .unwrap();
    assert!(
        v > 110.0,
        "after 100ms piezo should be very near 120V target: got {v}"
    );
}

#[test]
fn laser_out_of_range_rejected() {
    let mut m = MockMHS::new();
    let e = m
        .write(
            &"mock-laser-01".into(),
            "piezo.target",
            MhsValue::Float(200.0),
        )
        .unwrap_err();
    assert!(
        matches!(e, MhsError::SafetyViolation(..)),
        "expected SafetyViolation, got {e:?}"
    );
}

#[test]
fn laser_state_helper_works() {
    let _ = mock_laser_state();
}

// ── disturb: operator-side physics injection ────────────────────────
//
// `MockMHS::disturb` is how a scenario makes the world misbehave — a lock
// breaks, a chamber overheats — without asking the envelope for permission.
// It is deliberately NOT on the MhsClient trait: an agent that could call
// it could step around every limit the device enforces.

use quilt_mhs::mhs::mock::JournalEntry;

/// Everything the mock holds except its journal — every device's values,
/// latch and last-write times, the grants and the clock — as one
/// comparable string. A refused call may journal (a read does); nothing it
/// refuses may change the lab itself.
fn lab_fingerprint(m: &MockMHS) -> String {
    let mut lab = m.clone();
    lab.journal.clear();
    format!("{lab:?}")
}

#[test]
fn disturb_breaks_the_laser_lock_and_a_read_sees_it() {
    let mut m = MockMHS::new();
    let laser = "mock-laser-01".to_string();
    // The lock is held (2 = locked) …
    m.disturb(&laser, "lock.state", MhsValue::Float(2.0))
        .unwrap();
    assert_eq!(
        m.read(&laser, "lock.state").unwrap().value,
        MhsValue::Float(2.0)
    );
    // … and no command could have put it there: the channel is readable-only.
    assert!(matches!(
        m.write(&laser, "lock.state", MhsValue::Float(0.0)),
        Err(MhsError::Unknown(_))
    ));
    // Then the world takes the lock away (0 = unlocked).
    let sample = m
        .disturb(&laser, "lock.state", MhsValue::Float(0.0))
        .unwrap();
    assert_eq!(sample.device, laser);
    assert_eq!(sample.channel, "lock.state");
    assert_eq!(sample.value, MhsValue::Float(0.0));
    assert_eq!(
        sample.t, m.clock,
        "a disturbance is stamped with the device clock"
    );
    assert_eq!(
        m.read(&laser, "lock.state").unwrap().value,
        MhsValue::Float(0.0)
    );
}

#[test]
fn disturb_reaches_a_readable_channel_and_ignores_the_envelope() {
    let mut m = MockMHS::new();
    let inc = "mock-incubator-01".to_string();
    // chamber.temperature is readable-only: physics moves it, commands cannot.
    assert_eq!(
        m.read(&inc, "chamber.temperature").unwrap().value,
        MhsValue::Float(37.0)
    );
    assert!(matches!(
        m.write(&inc, "chamber.temperature", MhsValue::Float(45.0)),
        Err(MhsError::Unknown(_))
    ));
    m.disturb(&inc, "chamber.temperature", MhsValue::Float(45.0))
        .unwrap();
    assert_eq!(
        m.read(&inc, "chamber.temperature").unwrap().value,
        MhsValue::Float(45.0)
    );
    // The envelope is not consulted: 120 °C is far outside the declared
    // 5..50 range, but a heater fault does not ask. The same value, commanded,
    // is refused.
    m.disturb(&inc, "chamber.temperature", MhsValue::Float(120.0))
        .unwrap();
    assert_eq!(
        m.read(&inc, "chamber.temperature").unwrap().value,
        MhsValue::Float(120.0)
    );
    assert!(matches!(
        m.write(&inc, "chamber.setpoint", MhsValue::Float(120.0)),
        Err(MhsError::SafetyViolation(..))
    ));
}

#[test]
fn disturb_refuses_unknown_devices_channels_and_non_values() {
    let mut m = MockMHS::new();
    let laser = "mock-laser-01".to_string();
    let before = lab_fingerprint(&m);

    let e = m
        .disturb(
            &"mock-laser-99".to_string(),
            "lock.state",
            MhsValue::Float(0.0),
        )
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::Unknown(what) if what == "mock-laser-99"),
        "{e:?}"
    );

    let e = m
        .disturb(&laser, "lock.mode", MhsValue::Float(0.0))
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::Unknown(what) if what.contains("lock.mode")),
        "{e:?}"
    );

    // Physics can put an out-of-range number on a channel; it cannot put a
    // string where a number belongs, and NaN is never a reading.
    for bad in [MhsValue::Float(f64::NAN), MhsValue::Str("unlocked".into())] {
        let e = m.disturb(&laser, "lock.state", bad.clone()).unwrap_err();
        assert!(matches!(e, MhsError::BadValue(_)), "{bad:?}: {e:?}");
    }

    assert_eq!(
        lab_fingerprint(&m),
        before,
        "a refused disturb changes nothing"
    );
    assert!(
        !m.journal
            .iter()
            .any(|e| matches!(e, JournalEntry::Disturb { .. })),
        "a refused disturb is not journaled"
    );
}

#[test]
fn a_disturbance_is_journaled_as_a_disturbance_and_is_not_a_write() {
    let mut m = MockMHS::new();
    let laser = "mock-laser-01".to_string();
    let writes = m.write_count();
    m.disturb(&laser, "lock.state", MhsValue::Float(1.0))
        .unwrap();
    assert_eq!(m.write_count(), writes, "a disturbance is not a command");
    assert_eq!(
        m.journal.last(),
        Some(&JournalEntry::Disturb {
            device: laser.clone(),
            channel: "lock.state".to_string(),
            value: MhsValue::Float(1.0),
            t: 0.0,
        })
    );
}

#[test]
fn a_disturbance_neither_consumes_nor_resets_the_write_rate_window() {
    // joint1.target accepts 10 commands per second: one every 0.1 s.
    let mut m = MockMHS::new();
    let arm = "mock-arm-01".to_string();
    m.write(&arm, "joint1.target", MhsValue::Float(5.0))
        .unwrap();
    m.disturb(&arm, "joint1.target", MhsValue::Float(7.0))
        .unwrap();
    assert_eq!(
        m.read(&arm, "joint1.target").unwrap().value,
        MhsValue::Float(7.0)
    );
    // The disturbance did not reset the window: a command right after the
    // earlier one is still too soon.
    assert!(matches!(
        m.write(&arm, "joint1.target", MhsValue::Float(8.0)),
        Err(MhsError::SafetyViolation(..))
    ));
    m.tick(0.2).unwrap();
    m.write(&arm, "joint1.target", MhsValue::Float(8.0))
        .unwrap();

    // Nor does it open one: a channel that was only ever disturbed accepts
    // its first command immediately.
    let mut m = MockMHS::new();
    let scope = "mock-microscope-01".to_string();
    m.disturb(&scope, "stage.x_target", MhsValue::Float(1.0))
        .unwrap();
    m.write(&scope, "stage.x_target", MhsValue::Float(2.0))
        .unwrap();
    assert_eq!(
        m.read(&scope, "stage.x_target").unwrap().value,
        MhsValue::Float(2.0)
    );
}

#[test]
fn physics_still_happens_on_a_latched_device() {
    let mut m = MockMHS::new();
    let laser = "mock-laser-01".to_string();
    m.abort(&laser, "operator estop").unwrap();
    assert!(matches!(
        m.write(&laser, "piezo.target", MhsValue::Float(10.0)),
        Err(MhsError::Aborted(_))
    ));

    // The latch stops commands, not reality: the lock drops while latched …
    m.disturb(&laser, "lock.state", MhsValue::Float(0.0))
        .unwrap();
    assert_eq!(
        m.read(&laser, "lock.state").unwrap().value,
        MhsValue::Float(0.0)
    );
    // … and so does a value no command could land, on a writable channel.
    m.disturb(&laser, "piezo.target", MhsValue::Float(120.0))
        .unwrap();
    assert_eq!(
        m.read(&laser, "piezo.target").unwrap().value,
        MhsValue::Float(120.0)
    );

    // Commands are still refused, and the latch is exactly as it was.
    assert!(matches!(
        m.write(&laser, "piezo.target", MhsValue::Float(10.0)),
        Err(MhsError::Aborted(_))
    ));
    m.clear_abort(&laser).unwrap();
    assert_eq!(
        m.read(&laser, "piezo.target").unwrap().value,
        MhsValue::Float(120.0),
        "clearing the latch does not undo the disturbance"
    );
    m.write(&laser, "piezo.target", MhsValue::Float(10.0))
        .unwrap();
}
