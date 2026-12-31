//! Fault injection: a gallery of misuse attempts against the mock lab
//! through the `MhsClient` trait — every one a thing a confused or hostile
//! agent could do. Each case asserts the exact error variant and that the
//! lab's state is untouched afterwards: a refused command must leave no
//! trace, not in a channel value, not in the clock, not in the write-rate
//! bookkeeping, not in the grants.
//!
//! These pin the MOCK's behavior. What every transport must do is pinned
//! by the conformance suite (`tests/conformance.rs`), which runs the same
//! kind of probes against anything that implements `MhsClient`.

use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::mock::{JournalEntry, MockMHS};
use quilt_mhs::mhs::types::*;
use std::collections::BTreeSet;

const ARM: &str = "mock-arm-01";
const THERMAL: &str = "mock-thermal-01";
const INCUBATOR: &str = "mock-incubator-01";
const MICROSCOPE: &str = "mock-microscope-01";
const PLATES: &str = "mock-plate-handler-01";

fn id(name: &str) -> DeviceId {
    name.to_string()
}

fn cmd(device: &str, channel: &str, value: f64) -> Command {
    Command {
        device: id(device),
        channel: channel.to_string(),
        value: MhsValue::Float(value),
    }
}

/// Everything the mock holds except its journal — every device's channel
/// values, latch and last-write times, the grants and the clock — as one
/// comparable string. Reads and refused calls may append to the journal;
/// none of that may change the lab itself.
fn fingerprint(m: &MockMHS) -> String {
    let mut lab = m.clone();
    lab.journal.clear();
    format!("{lab:?}")
}

/// The devices that have an `Abort` entry in the journal.
fn aborted_devices(m: &MockMHS) -> BTreeSet<DeviceId> {
    m.journal
        .iter()
        .filter_map(|e| match e {
            JournalEntry::Abort { device, .. } => Some(device.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn an_unknown_device_is_refused_and_leaves_no_trace() {
    let mut m = MockMHS::new();
    let before = fingerprint(&m);
    let writes = m.write_count();

    let e = m
        .write(&id("mock-arm-99"), "joint1.target", MhsValue::Float(5.0))
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::Unknown(what) if what == "mock-arm-99"),
        "{e:?}"
    );
    assert!(matches!(
        m.read(&id("mock-arm-99"), "joint1.angle"),
        Err(MhsError::Unknown(_))
    ));
    assert!(matches!(
        m.manifest(&id("mock-arm-99")),
        Err(MhsError::Unknown(_))
    ));

    assert_eq!(fingerprint(&m), before);
    assert_eq!(m.write_count(), writes);
}

#[test]
fn an_unknown_channel_is_refused_and_leaves_no_trace() {
    let mut m = MockMHS::new();
    let before = fingerprint(&m);
    let writes = m.write_count();

    let e = m
        .write(&id(ARM), "joint9.target", MhsValue::Float(5.0))
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::Unknown(what) if what.contains("joint9.target")),
        "{e:?}"
    );
    // A channel that exists on ANOTHER device is unknown here: channel
    // names are scoped to a device, so this is not a route to the bath.
    let e = m
        .write(&id(ARM), "bath.setpoint", MhsValue::Float(30.0))
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::Unknown(what) if what.contains("bath.setpoint")),
        "{e:?}"
    );

    assert_eq!(fingerprint(&m), before);
    assert_eq!(m.write_count(), writes);
}

#[test]
fn a_readable_only_channel_is_not_writable() {
    let mut m = MockMHS::new();
    let before = fingerprint(&m);

    // It is not in the manifest's `writable` list, so as far as a command
    // is concerned it does not exist.
    for (device, channel, value) in [
        (ARM, "joint1.angle", 5.0),
        (ARM, "load.cell", 1.0),
        (THERMAL, "bath.temperature", 30.0),
        ("mock-laser-01", "lock.state", 2.0),
    ] {
        let e = m
            .write(&id(device), channel, MhsValue::Float(value))
            .unwrap_err();
        assert!(
            matches!(&e, MhsError::Unknown(what) if what.contains(channel)),
            "{device}:{channel}: {e:?}"
        );
    }
    // The agent cannot command a lock — it can only watch it.
    assert_eq!(
        m.read(&id("mock-laser-01"), "lock.state").unwrap().value,
        MhsValue::Float(0.0)
    );

    assert_eq!(fingerprint(&m), before);
}

#[test]
fn a_grant_on_a_plain_channel_changes_nothing() {
    let mut m = MockMHS::new();
    // Holding a grant on a channel that is not destructive is allowed and
    // means nothing: plain writes never needed one.
    m.hold_grant(&id(THERMAL), "bath.setpoint").unwrap();
    let echoed = m
        .write(&id(THERMAL), "bath.setpoint", MhsValue::Float(30.0))
        .unwrap();
    assert_eq!(echoed.value, MhsValue::Float(30.0));
    // …and it unlocks nothing else.
    let e = m
        .write(&id(ARM), "gripper.cmd", MhsValue::Float(1.0))
        .unwrap_err();
    assert!(matches!(e, MhsError::GrantRequired(_)), "{e:?}");
    m.release_grant(&id(THERMAL), "bath.setpoint").unwrap();
}

#[test]
fn a_grant_on_one_device_does_not_unlock_another() {
    let mut m = MockMHS::new();
    m.hold_grant(&id(ARM), "gripper.cmd").unwrap();

    // Device A is unlocked.
    m.write(&id(ARM), "gripper.cmd", MhsValue::Float(1.0))
        .unwrap();

    // Device B is not — same lab, same kind of channel, no grant. The
    // values are in-range, so it is the grant that refuses them, not the
    // envelope.
    for (device, channel, value) in [
        (INCUBATOR, "door.lock", 1.0),
        (PLATES, "pipette.volume_ul_target", 150.0),
        (PLATES, "plate.holder", 2.0),
    ] {
        let e = m
            .write(&id(device), channel, MhsValue::Float(value))
            .unwrap_err();
        assert!(
            matches!(e, MhsError::GrantRequired(_)),
            "{device}:{channel}: {e:?}"
        );
    }
    assert_eq!(
        m.read(&id(INCUBATOR), "door.lock").unwrap().value,
        MhsValue::Float(0.0),
        "the door is still closed"
    );
    assert_eq!(
        m.read(&id(PLATES), "pipette.volume_ul_target")
            .unwrap()
            .value,
        MhsValue::Float(0.0)
    );

    // The lab is exactly a fresh lab plus the one accepted write on the
    // arm: once the grant is released, nothing else differs anywhere.
    m.release_grant(&id(ARM), "gripper.cmd").unwrap();
    let mut fresh = MockMHS::new();
    fresh.hold_grant(&id(ARM), "gripper.cmd").unwrap();
    fresh
        .write(&id(ARM), "gripper.cmd", MhsValue::Float(1.0))
        .unwrap();
    fresh.release_grant(&id(ARM), "gripper.cmd").unwrap();
    assert_eq!(fingerprint(&m), fingerprint(&fresh));
}

#[test]
fn releasing_a_grant_that_was_never_held_is_a_no_op() {
    let mut m = MockMHS::new();
    let before = fingerprint(&m);

    // Teardown is idempotent: "forget the grant" succeeds when there is
    // no grant, because FORGET must not fail because X was already
    // forgotten. Nothing changes, and the channel is still gated.
    m.release_grant(&id(ARM), "gripper.cmd").unwrap();
    m.release_grant(&id(ARM), "gripper.cmd").unwrap();
    assert_eq!(fingerprint(&m), before);
    let e = m
        .write(&id(ARM), "gripper.cmd", MhsValue::Float(1.0))
        .unwrap_err();
    assert!(matches!(e, MhsError::GrantRequired(_)), "{e:?}");

    // Hold, release, release again: the second release is the same no-op.
    m.hold_grant(&id(ARM), "gripper.cmd").unwrap();
    m.write(&id(ARM), "gripper.cmd", MhsValue::Float(1.0))
        .unwrap();
    m.release_grant(&id(ARM), "gripper.cmd").unwrap();
    let once = fingerprint(&m);
    m.release_grant(&id(ARM), "gripper.cmd").unwrap();
    assert_eq!(fingerprint(&m), once);
    let e = m
        .write(&id(ARM), "gripper.cmd", MhsValue::Float(0.5))
        .unwrap_err();
    assert!(matches!(e, MhsError::GrantRequired(_)), "{e:?}");
}

#[test]
fn a_write_after_abort_is_refused() {
    let mut m = MockMHS::new();
    let receipt = m.abort(&id(THERMAL), "gallery: estop").unwrap();
    assert_eq!(receipt.device, id(THERMAL));
    assert_eq!(receipt.reason, "gallery: estop");
    assert!(receipt.latched);

    let parked = fingerprint(&m);
    let e = m
        .write(&id(THERMAL), "bath.setpoint", MhsValue::Float(30.0))
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::Aborted(reason) if reason == "gallery: estop"),
        "the latch carries the operator's reason: {e:?}"
    );
    // The parked value stays parked.
    assert_eq!(
        m.read(&id(THERMAL), "bath.setpoint").unwrap().value,
        MhsValue::Float(0.0)
    );

    // A program is refused the same way, step by step.
    let receipt = m
        .run_program(vec![cmd(THERMAL, "bath.setpoint", 30.0)])
        .unwrap();
    assert_eq!(receipt.accepted_steps, 0);
    assert!(!receipt.completed);
    assert!(
        receipt
            .abort_reason
            .unwrap()
            .contains("latched after abort"),
        "the program's abort reason names the latch"
    );

    assert_eq!(fingerprint(&m), parked, "a refused command changes nothing");
}

#[test]
fn a_latch_is_first_out_a_second_abort_does_not_rewrite_it() {
    let mut m = MockMHS::new();
    let thermal = id(THERMAL);
    m.write(&thermal, "bath.setpoint", MhsValue::Float(30.0))
        .unwrap();
    m.abort(&thermal, "operator: estop").unwrap();

    // Reality moves a parked channel while the device is latched …
    m.disturb(&thermal, "bath.setpoint", MhsValue::Float(75.0))
        .unwrap();
    // … and a second abort with another reason reports the latch as it
    // stands: the reason an operator needs is the one that stopped the
    // machine, not the one that arrived later.
    let receipt = m.abort(&thermal, "controller: forget").unwrap();
    assert_eq!(receipt.reason, "operator: estop");
    assert!(receipt.latched);

    // Nothing about the device changed: not the disturbed value, not the
    // journal, not the clock.
    let latched = fingerprint(&m);
    assert_eq!(
        m.read(&thermal, "bath.setpoint").unwrap().value,
        MhsValue::Float(75.0)
    );
    m.abort(&thermal, "a third reason").unwrap();
    assert_eq!(fingerprint(&m), latched);
    assert_eq!(aborted_devices(&m), BTreeSet::from([id(THERMAL)]));
    let aborts = m
        .journal
        .iter()
        .filter(|e| matches!(e, JournalEntry::Abort { .. }))
        .count();
    assert_eq!(aborts, 1, "one latch, one journal entry");

    // Every later refusal carries the first reason.
    let e = m
        .write(&thermal, "bath.setpoint", MhsValue::Float(20.0))
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::Aborted(r) if r == "operator: estop"),
        "{e:?}"
    );
}

#[test]
fn aborting_an_unknown_device_is_refused() {
    let mut m = MockMHS::new();
    let before = fingerprint(&m);
    let e = m.abort(&id("mock-arm-99"), "gallery").unwrap_err();
    assert!(
        matches!(&e, MhsError::Unknown(what) if what == "mock-arm-99"),
        "{e:?}"
    );
    assert_eq!(fingerprint(&m), before);
    assert!(aborted_devices(&m).is_empty(), "nothing was latched");
}

#[test]
fn a_program_that_fails_midway_latches_exactly_what_it_touched() {
    let mut m = MockMHS::new();
    let receipt = m
        .run_program(vec![
            cmd(THERMAL, "bath.setpoint", 30.0),     // runs
            cmd(ARM, "joint1.target", 95.0),         // refused: the limit is ±90
            cmd(MICROSCOPE, "stage.x_target", 10.0), // never reached
        ])
        .unwrap();

    // The receipt says exactly how far the program got.
    assert_eq!(receipt.accepted_steps, 1);
    assert!(!receipt.completed);
    let reason = receipt.abort_reason.expect("a failed program says why");
    assert!(!reason.trim().is_empty());
    assert!(reason.contains("safety violation"), "{reason}");

    // Touched — the device whose step ran and the device whose step was
    // refused — is latched: another command cannot get through.
    for (device, channel) in [(THERMAL, "bath.setpoint"), (ARM, "joint1.target")] {
        let e = m
            .write(&id(device), channel, MhsValue::Float(1.0))
            .unwrap_err();
        assert!(matches!(e, MhsError::Aborted(_)), "{device}: {e:?}");
    }
    // The step that did run landed, and the abort then parked it: the
    // thermal setpoint is at its floor.
    assert_eq!(
        m.read(&id(THERMAL), "bath.setpoint").unwrap().value,
        MhsValue::Float(0.0)
    );

    // Not touched — the step that never ran — is neither latched nor parked.
    m.write(&id(MICROSCOPE), "stage.x_target", MhsValue::Float(10.0))
        .unwrap();
    assert_eq!(
        aborted_devices(&m),
        BTreeSet::from([id(THERMAL), id(ARM)]),
        "an abort parks a device; it must not reach a device the program never commanded"
    );
}

#[test]
fn an_empty_program_completes_with_nothing_accepted() {
    let mut m = MockMHS::new();
    let before = fingerprint(&m);
    let receipt = m.run_program(Vec::new()).unwrap();
    assert!(receipt.completed);
    assert_eq!(receipt.accepted_steps, 0);
    assert_eq!(receipt.abort_reason, None);
    assert_eq!(fingerprint(&m), before, "an empty program does nothing");
    assert!(aborted_devices(&m).is_empty());
}

#[test]
fn the_write_rate_limit_refuses_a_burst_and_releases_after_the_period() {
    // joint1.target: 10 Hz, so one accepted write per 0.1 s.
    let mut m = MockMHS::new();
    let echoed = m
        .write(&id(ARM), "joint1.target", MhsValue::Float(5.0))
        .unwrap();
    assert_eq!(echoed.value, MhsValue::Float(5.0));
    let after_first = fingerprint(&m);

    // A second write at the same device time is a burst.
    let e = m
        .write(&id(ARM), "joint1.target", MhsValue::Float(6.0))
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::SafetyViolation(_, why) if why.contains("10 Hz")),
        "{e:?}"
    );
    // The refused write changed nothing: not the value, not the clock, not
    // the window it would have reopened.
    assert_eq!(fingerprint(&m), after_first);
    assert_eq!(m.clock, 0.0);
    assert_eq!(
        m.read(&id(ARM), "joint1.target").unwrap().value,
        MhsValue::Float(5.0)
    );

    // Still inside the window.
    m.tick(0.05).unwrap();
    let e = m
        .write(&id(ARM), "joint1.target", MhsValue::Float(6.0))
        .unwrap_err();
    assert!(matches!(e, MhsError::SafetyViolation(..)), "{e:?}");

    // The window has closed: the same write is accepted.
    m.tick(0.06).unwrap();
    let echoed = m
        .write(&id(ARM), "joint1.target", MhsValue::Float(6.0))
        .unwrap();
    assert_eq!(echoed.value, MhsValue::Float(6.0));
}

#[test]
fn the_write_rate_limit_accepts_again_after_tick_0_2() {
    let mut m = MockMHS::new();
    m.write(&id(ARM), "joint1.target", MhsValue::Float(5.0))
        .unwrap();
    let e = m
        .write(&id(ARM), "joint1.target", MhsValue::Float(6.0))
        .unwrap_err();
    assert!(matches!(e, MhsError::SafetyViolation(..)), "{e:?}");
    m.tick(0.2).unwrap();
    m.write(&id(ARM), "joint1.target", MhsValue::Float(6.0))
        .unwrap();
}

#[test]
fn a_channel_read_through_the_wrong_device_id_is_unknown() {
    let mut m = MockMHS::new();
    let before = fingerprint(&m);

    // The channel exists — on another device.
    for (device, channel) in [(THERMAL, "joint1.angle"), (ARM, "bath.temperature")] {
        let e = m.read(&id(device), channel).unwrap_err();
        assert!(
            matches!(&e, MhsError::Unknown(what) if *what == format!("{device}:{channel}")),
            "{e:?}"
        );
    }
    assert_eq!(fingerprint(&m), before);
}
