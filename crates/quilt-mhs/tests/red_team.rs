//! RED TEAM — adversarial probes written by someone who does not believe a
//! safety claim until a test makes it true.
//!
//! Every test here goes through the PUBLIC API only. Tests whose name has no
//! prefix pin behavior that is CORRECT today: they are the evidence that the
//! contract holds at that point. Tests prefixed `x_` assert the CORRECT
//! behavior; every defect they found is fixed and pinned here. Each assertion
//! message names the hazard in one sentence. None of them has been weakened
//! to go green.
//!
//! Areas: numeric edge cases at the range check, the write-rate limiter and
//! the clock it reads, `disturb`, latch/grant interplay, program receipts,
//! the conformance suite's ability to be gamed, `validate()`, the
//! controller's EFFECT/FORGET/grant bookkeeping, and the device profile.

use quilt_mhs::controller::{OpEvent, QuiltMhsAdapter};
use quilt_mhs::device::federation::{FederationPair, PairSide};
use quilt_mhs::device::{QuiltDeviceProfile, SheetCellKind, SheetRuntime};
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::conformance::{all_pass, core_passes, report, run_conformance, CheckResult};
use quilt_mhs::mhs::mock::{mock_thermal, MockMHS};
use quilt_mhs::mhs::types::*;
use std::collections::BTreeSet;

const ARM: &str = "mock-arm-01";
const INCUBATOR: &str = "mock-incubator-01";
const THERMAL: &str = "mock-thermal-01";
const PLATES: &str = "mock-plate-handler-01";
const MICRO: &str = "mock-microscope-01";
const LASER: &str = "mock-laser-01";

fn id(s: &str) -> DeviceId {
    s.to_string()
}

fn f(x: f64) -> MhsValue {
    MhsValue::Float(x)
}

fn cmd(device: &str, channel: &str, value: f64) -> Command {
    Command {
        device: id(device),
        channel: channel.to_string(),
        value: f(value),
    }
}

/// Everything the mock holds except its journal, as one comparable string:
/// every value, every latch, every `last_write` entry, the grants, the clock.
fn fingerprint(m: &MockMHS) -> String {
    let mut lab = m.clone();
    lab.journal.clear();
    format!("{lab:?}")
}

fn aborted_devices(m: &MockMHS) -> BTreeSet<DeviceId> {
    m.journal
        .iter()
        .filter_map(|e| match e {
            quilt_mhs::mhs::mock::JournalEntry::Abort { device, .. } => Some(device.clone()),
            _ => None,
        })
        .collect()
}

fn num(s: MhsResult<Sample>) -> f64 {
    s.unwrap().value.as_f64().unwrap()
}

// ═══════════════════════════════════════════════════════════════════════
// 1. The range check: boundaries, signed zero, subnormals, Int precision
// ═══════════════════════════════════════════════════════════════════════

/// The declared interval is closed: both ends are accepted and the nearest
/// representable neighbours on either side are refused.
#[test]
fn the_range_is_a_closed_interval_and_its_neighbours_are_refused() {
    let mut m = MockMHS::new();
    let bath = id(THERMAL);

    // Exactly on the bounds: accepted.
    for edge in [0.0, 100.0] {
        let s = m.write(&bath, "bath.setpoint", f(edge)).unwrap();
        assert_eq!(s.value, f(edge), "bound {edge} is inside [0, 100]");
    }

    // One representable step outside on each side: refused, state unchanged.
    // The float just below +0.0 on the number line is the smallest negative
    // subnormal: the bits of -0.0 plus one.
    let just_below_zero = f64::from_bits((-0.0f64).to_bits() + 1);
    let just_above_100 = f64::from_bits(100.0f64.to_bits() + 1);
    assert!(just_below_zero < 0.0 && just_above_100 > 100.0);
    for outside in [just_below_zero, just_above_100, -f64::MIN_POSITIVE] {
        let before = fingerprint(&m);
        let e = m.write(&bath, "bath.setpoint", f(outside)).unwrap_err();
        assert!(
            matches!(e, MhsError::SafetyViolation(..)),
            "{outside:e} must be a SafetyViolation, got {e:?}"
        );
        assert_eq!(fingerprint(&m), before);
    }

    // Signed zero is zero: -0.0 sits on the lower bound and is accepted.
    let s = m.write(&bath, "bath.setpoint", f(-0.0)).unwrap();
    assert_eq!(s.value, f(-0.0));
    // A positive subnormal is a legitimate in-range number.
    m.write(&bath, "bath.setpoint", f(f64::from_bits(1)))
        .unwrap();

    // A fractional lower bound: 0.1 ms is the shortest legal exposure, the
    // float just below it is not.
    let micro = id(MICRO);
    m.write(&micro, "camera.exposure_ms", f(0.1)).unwrap();
    let e = m
        .write(
            &micro,
            "camera.exposure_ms",
            f(f64::from_bits(0.1f64.to_bits() - 1)),
        )
        .unwrap_err();
    assert!(matches!(e, MhsError::SafetyViolation(..)), "{e:?}");
}

/// `Int(i64::MIN)` / `Int(i64::MAX)` on every shipped range: the `as f64`
/// widening is coarse up there, but no shipped range comes anywhere near
/// 2^53, so the value lands far outside and is refused without a trace.
#[test]
fn int_extremes_are_refused_by_every_shipped_range_and_change_nothing() {
    let mut m = MockMHS::new();
    let targets = [
        (ARM, "joint1.target"),
        (ARM, "gripper.cmd"), // destructive: envelope must still fire first
        (THERMAL, "bath.setpoint"),
        (MICRO, "camera.exposure_ms"),
        (PLATES, "plate.holder"),
        (LASER, "piezo.target"),
    ];
    for (dev, channel) in targets {
        for extreme in [i64::MIN, i64::MAX] {
            let before = fingerprint(&m);
            let e = m
                .write(&id(dev), channel, MhsValue::Int(extreme))
                .unwrap_err();
            assert!(
                matches!(e, MhsError::SafetyViolation(..)),
                "{dev}:{channel} <- Int({extreme}) must be a SafetyViolation, got {e:?}"
            );
            assert_eq!(fingerprint(&m), before, "a refused write changes nothing");
        }
    }
}

/// `as_f64` rounds integers above 2^53. The range check sees the ROUNDED
/// value, so an `Int` one past a large ceiling is accepted and stored — a
/// value outside the declared envelope is now on the channel.
#[test]
fn an_int_one_past_a_large_range_ceiling_is_refused() {
    let ceiling = 9_007_199_254_740_992.0_f64; // 2^53, exactly representable
    let mut sheet = SheetRuntime::new();
    sheet.define(
        "counts",
        SheetCellKind::Io,
        f(0.0),
        Some((0.0, ceiling)),
        false,
    );
    let mut p = QuiltDeviceProfile::new("big-counter", "m", sheet, vec![]);
    let dev = id("big-counter");
    assert!(
        p.build_manifest().validate().is_ok(),
        "the envelope under test must itself be a valid manifest"
    );

    // Control: the ceiling itself is inside and lands.
    p.write(&dev, "counts", MhsValue::Int(9_007_199_254_740_992))
        .unwrap();

    // 2^53 + 1 is outside [0, 2^53]. It rounds to 2^53 as an f64.
    let over = 9_007_199_254_740_993_i64;
    assert_eq!(
        over as f64, ceiling,
        "the premise: the widening loses the +1"
    );
    let e = p.write(&dev, "counts", MhsValue::Int(over)).unwrap_err();
    assert!(
        matches!(e, MhsError::SafetyViolation(..)),
        "Int({over}) was accepted on a channel whose declared ceiling is {ceiling}: \
         the range check must compare the integer, not its rounded f64 image"
    );
    assert_eq!(
        p.sheet.get("counts"),
        Some(&MhsValue::Int(9_007_199_254_740_992)),
        "a refused write must leave the stored value alone"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 2. The write-rate limiter and the clock it reads
// ═══════════════════════════════════════════════════════════════════════

/// `joint1.target` is 10 Hz. Exactly one period after an accepted write the
/// next write is accepted; anything less is refused; a refused write does
/// not move the window.
#[test]
fn the_rate_window_is_exactly_one_period_and_only_accepted_writes_move_it() {
    // Exactly one period: accepted.
    let mut m = MockMHS::new();
    let arm = id(ARM);
    m.write(&arm, "joint1.target", f(5.0)).unwrap();
    m.tick(1.0 / 10.0).unwrap();
    assert_eq!(m.clock, 0.1);
    m.write(&arm, "joint1.target", f(6.0)).unwrap();

    // Slightly less than one period: refused, and the refusal changes nothing.
    let mut m = MockMHS::new();
    m.write(&arm, "joint1.target", f(5.0)).unwrap();
    m.tick(0.099).unwrap();
    let before = fingerprint(&m);
    let e = m.write(&arm, "joint1.target", f(6.0)).unwrap_err();
    assert!(matches!(e, MhsError::SafetyViolation(..)), "{e:?}");
    assert_eq!(
        fingerprint(&m),
        before,
        "a refused write must not touch the rate bookkeeping"
    );

    // A refused write must not re-arm the window from ITS OWN time either.
    // Half a period in, a write is refused; half a period later the elapsed
    // time since the last ACCEPTED write is exactly one period, and the
    // write is accepted. Had the refusal stamped `last_write`, it would
    // still be refused.
    let mut m = MockMHS::new();
    m.write(&arm, "joint1.target", f(5.0)).unwrap();
    m.tick(0.05).unwrap();
    assert!(matches!(
        m.write(&arm, "joint1.target", f(6.0)),
        Err(MhsError::SafetyViolation(..))
    ));
    m.tick(0.05).unwrap();
    assert_eq!(m.clock, 0.1);
    m.write(&arm, "joint1.target", f(6.0)).unwrap();
}

/// `dt` is finite and positive, so the tick is accepted — but the SUM
/// overflows to +inf. The clock is now non-finite, which is the state the
/// `NotMonotonic` guard exists to prevent ("NaN would poison the clock
/// forever"); infinity poisons it just as permanently.
#[test]
fn a_tick_that_would_overflow_the_clock_is_refused() {
    let mut m = MockMHS::new();
    m.tick(f64::MAX).unwrap(); // fine: the clock is f64::MAX, still finite
    let r = m.tick(f64::MAX);
    assert!(
        matches!(r, Err(MhsError::NotMonotonic)) && m.clock.is_finite(),
        "two finite steps took the device clock to {} — a step whose sum is not finite \
         must be refused like NaN is, or every later timestamp is poisoned",
        m.clock
    );
}

/// The rate limiter computes `now - last_write`. With both at +inf that is
/// NaN, `NaN < period` is false, and the limiter never refuses again: the
/// declared 10 Hz limit on the arm has been switched off by two `poll` calls.
#[test]
fn the_rate_limit_survives_a_clock_overflow() {
    let mut m = MockMHS::new();
    let arm = id(ARM);
    // `poll` is on the MhsClient trait: this is an agent-reachable path.
    MhsClient::poll(&mut m, f64::MAX).unwrap();
    // The overflow itself is refused (see the test above); the defence
    // here is the second layer: at a clock of f64::MAX the limiter holds.
    assert!(matches!(
        MhsClient::poll(&mut m, f64::MAX),
        Err(MhsError::NotMonotonic)
    ));

    m.write(&arm, "joint1.target", f(5.0)).unwrap();
    let e = m.write(&arm, "joint1.target", f(6.0)).unwrap_err();
    assert!(
        matches!(e, MhsError::SafetyViolation(..)),
        "with the clock at {}, a second write at the same instant was ACCEPTED: \
         the write-rate limit fails open once `now - last_write` is NaN",
        m.clock
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 3. disturb — operator-side physics
// ═══════════════════════════════════════════════════════════════════════

/// A disturbance on a lag SOURCE moves the target the physical quantity
/// follows, and it lands outside the envelope a command must respect.
#[test]
fn disturb_moves_a_lag_target_and_ignores_the_range_a_command_must_obey() {
    let mut m = MockMHS::new();
    let bath = id(THERMAL);

    // bath.setpoint is the lag source for bath.temperature.
    m.disturb(&bath, "bath.setpoint", f(80.0)).unwrap();
    assert_eq!(num(m.read(&bath, "bath.setpoint")), 80.0);
    m.tick(20.0).unwrap(); // one time constant
    let temperature = num(m.read(&bath, "bath.temperature"));
    assert!(
        temperature > 22.0 && temperature < 80.0,
        "the bath must follow the disturbed setpoint, not the old one: {temperature}"
    );

    // Physics is not asked for permission; a command is.
    m.disturb(&bath, "bath.setpoint", f(500.0)).unwrap();
    assert_eq!(num(m.read(&bath, "bath.setpoint")), 500.0);
    assert!(matches!(
        m.write(&bath, "bath.setpoint", f(500.0)),
        Err(MhsError::SafetyViolation(..))
    ));
}

// ═══════════════════════════════════════════════════════════════════════
// 4. Latch and grant interplay
// ═══════════════════════════════════════════════════════════════════════

/// A-13: "a grant cannot be held 'through' a latch." The mock drops grants
/// when it latches, but it hands out NEW ones while latched, and those
/// survive the operator's clear: the destructive channel is armed the moment
/// the operator unlatches, with a grant nobody asked for since the estop.
#[test]
fn a_grant_taken_while_latched_does_not_survive_the_operators_clear() {
    let mut m = MockMHS::new();
    let arm = id(ARM);
    m.abort(&arm, "estop").unwrap();
    // Requested DURING the latch. The transport refuses it (A-13); either
    // way it must not be live after the operator's clear.
    let _ = m.hold_grant(&arm, "gripper.cmd");
    m.clear_abort(&arm).unwrap(); // the operator unlatches

    let e = m.write(&arm, "gripper.cmd", f(1.0)).unwrap_err();
    assert!(
        matches!(e, MhsError::GrantRequired(_)),
        "after estop -> hold_grant -> clear_abort the destructive write went through: \
         a grant acquired during the latch outlived it"
    );
}

/// The same sequence on the substrate side.
#[test]
fn a_profile_grant_taken_while_latched_does_not_survive_clear_abort() {
    let mut p = QuiltDeviceProfile::demo("boat");
    let dev = id("boat");
    p.abort(&dev, "estop").unwrap();
    let _ = p.hold_grant(&dev, "engine.scram"); // refused while latched (A-13)
    p.clear_abort();

    let e = p
        .write(&dev, "engine.scram", MhsValue::Bool(true))
        .unwrap_err();
    assert!(
        matches!(e, MhsError::GrantRequired(_)),
        "clear_abort handed back a profile with a live grant on the scram: {e:?}"
    );
}

/// A grant on a channel is the transport's say-so that a destructive write
/// may proceed; the reason recorded with a latch is what the operator reads
/// to decide whether clearing it is safe. An empty reason is accepted today
/// and, because latches are first-out, it permanently blanks the slot.
#[test]
fn abort_refuses_an_empty_reason() {
    let mut m = MockMHS::new();
    let thermal = id(THERMAL);
    for blank in ["", "   "] {
        let r = m.abort(&thermal, blank);
        assert!(
            r.is_err(),
            "abort({blank:?}) latched the device: the operator who decides whether to \
             clear the latch is told nothing about why it stopped"
        );
    }
    // A refused abort latches nothing: the device is still live.
    m.write(&thermal, "bath.setpoint", f(50.0)).unwrap();
    // A real reason latches, and it is the one every later refusal repeats.
    m.abort(&thermal, "operator estop").unwrap();
    let held = m.write(&thermal, "bath.setpoint", f(51.0)).unwrap_err();
    assert!(
        matches!(&held, MhsError::Aborted(reason) if reason == "operator estop"),
        "and the real reason is the one every later refusal repeats: {held:?}"
    );
}

/// The latch is step 1 of the envelope order: once latched, nothing about
/// the channel or the value is even looked at.
#[test]
fn once_latched_the_latch_is_reported_before_channel_or_value() {
    let mut m = MockMHS::new();
    let thermal = id(THERMAL);
    m.abort(&thermal, "estop").unwrap();
    for (channel, value) in [
        ("no-such-channel", f(1.0)),
        ("bath.setpoint", f(f64::NAN)),
        ("bath.temperature", f(1.0)), // readable-only
        ("bath.setpoint", f(50.0)),   // perfectly legal write
    ] {
        let e = m.write(&thermal, channel, value).unwrap_err();
        assert!(matches!(e, MhsError::Aborted(_)), "{channel}: {e:?}");
    }
    // Reads still work: an operator can inspect a latched device.
    assert_eq!(num(m.read(&thermal, "bath.setpoint")), 0.0);
}

// ═══════════════════════════════════════════════════════════════════════
// 5. Abort parking — A-9 says "safe end"
// ═══════════════════════════════════════════════════════════════════════

/// A-9 and the code comment say abort parks a channel at "the safe end of
/// its range". The mock parks at the LOW end. For a zero-anchored range
/// (0..100) that is rest and it is safe. For a symmetric range the low end
/// is an extreme of travel, so the "estop" commands the mechanism to drive
/// there — and the control loop, which does not stop for a latch, takes it.
#[test]
fn abort_must_not_command_a_symmetric_range_channel_to_its_extreme() {
    let mut m = MockMHS::new();

    // Control — zero-anchored range: parks at 0, which is off. This is a
    // safe park and it is what A-9 promises.
    let thermal = id(THERMAL);
    m.write(&thermal, "bath.setpoint", f(60.0)).unwrap();
    m.abort(&thermal, "estop").unwrap();
    assert_eq!(num(m.read(&thermal, "bath.setpoint")), 0.0);

    // The arm sits at rest, 0 degrees. Abort parks joint1.target at -90:
    // the negative end of a symmetric range, full travel from rest — and
    // the control loop does not stop for a latch, so the joint follows.
    let arm = id(ARM);
    assert_eq!(num(m.read(&arm, "joint1.angle")), 0.0);
    m.abort(&arm, "estop").unwrap();
    let parked = num(m.read(&arm, "joint1.target"));
    m.tick(5.0).unwrap(); // ~8 time constants
    let angle = num(m.read(&arm, "joint1.angle"));
    assert_ne!(
        parked, -90.0,
        "abort parked the arm's joint target at the negative limit of its range and, one \
         control step later, the joint reads {angle} degrees: an estop must hold or rest a \
         mechanism, never command it to an extreme"
    );

    // The same shape on the microscope: focus and stage are symmetric too.
    let micro = id(MICRO);
    m.abort(&micro, "estop").unwrap();
    assert_ne!(num(m.read(&micro, "objective.z_target")), -2.0);
    assert_ne!(num(m.read(&micro, "stage.x_target")), -100.0);
}

// ═══════════════════════════════════════════════════════════════════════
// 6. Programs and their receipts
// ═══════════════════════════════════════════════════════════════════════

/// An empty program has nothing to refuse; on a latched device it completes
/// with zero steps and changes nothing.
#[test]
fn an_empty_program_on_a_latched_device_changes_nothing() {
    let mut m = MockMHS::new();
    let thermal = id(THERMAL);
    m.abort(&thermal, "estop").unwrap();
    let before = fingerprint(&m);
    let r = m.run_program(Vec::new()).unwrap();
    assert!(r.completed);
    assert_eq!(r.accepted_steps, 0);
    assert_eq!(r.abort_reason, None);
    assert_eq!(fingerprint(&m), before);
}

/// A step naming a device that does not exist stops the program; the devices
/// the program DID reach are latched, the one it never reached is not, and
/// the receipt says exactly that.
#[test]
fn a_program_naming_an_unknown_device_latches_what_it_reached_and_says_why() {
    let mut m = MockMHS::new();
    let r = m
        .run_program(vec![
            cmd(THERMAL, "bath.setpoint", 30.0),
            cmd("mock-arm-99", "joint1.target", 1.0),
            cmd(ARM, "joint1.target", 1.0),
        ])
        .unwrap();
    assert_eq!(r.accepted_steps, 1);
    assert!(!r.completed);
    let reason = r.abort_reason.unwrap();
    assert!(reason.contains("mock-arm-99"), "{reason}");
    assert_eq!(aborted_devices(&m), BTreeSet::from([id(THERMAL)]));
    assert!(matches!(
        m.write(&id(THERMAL), "bath.setpoint", f(1.0)),
        Err(MhsError::Aborted(_))
    ));
    m.write(&id(ARM), "joint1.target", f(1.0)).unwrap(); // never reached
}

/// `ProgramReceipt::completed` documents: "False means the device aborted at
/// step `accepted_steps`". A step for another device returns early on the
/// profile, before the latch: the earlier step stays applied and nothing is
/// latched, so the receipt claims an abort that never happened.
#[test]
fn a_profile_program_with_a_foreign_device_step_latches_the_sheet() {
    let mut p = QuiltDeviceProfile::demo("boat");
    let dev = id("boat");
    let r = p
        .run_program(vec![
            cmd("boat", "pump.duty", 50.0),
            cmd("elsewhere", "x", 1.0),
        ])
        .unwrap();
    assert_eq!(r.accepted_steps, 1);
    assert!(!r.completed);
    // The abort that the receipt reports actually happened — and an abort
    // parks every IO cell, so the accepted step does not stay applied.
    assert_eq!(
        p.sheet.get("pump.duty"),
        Some(&f(0.0)),
        "abort parked the IO cell"
    );
    let e = p.write(&dev, "pump.duty", f(10.0)).unwrap_err();
    assert!(
        matches!(e, MhsError::Aborted(_)),
        "the receipt says the sheet aborted at step 1, but a write went through ({e:?}): \
         a half-applied program left the sheet live"
    );
}

/// Through a federation link the same program aborts the FOREIGN device id
/// (which fails silently) instead of the remote that already applied a step.
#[test]
fn a_federated_program_with_a_foreign_device_step_latches_the_remote() {
    let mut pair = FederationPair::demo();
    let r = pair
        .a
        .run_program(vec![
            cmd("quilt-B", "pump.duty", 50.0),
            cmd("elsewhere", "x", 1.0),
        ])
        .unwrap();
    assert_eq!(r.accepted_steps, 1);
    assert!(!r.completed);
    let e = pair
        .sheet(PairSide::B)
        .write(&id("quilt-B"), "pump.duty", f(10.0))
        .unwrap_err();
    assert!(
        matches!(e, MhsError::Aborted(_)),
        "a rejected federated program must latch the remote that applied a step, got {e:?}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 7. Manifest validation
// ═══════════════════════════════════════════════════════════════════════

/// `validate()` judges well-formedness, not physical plausibility: a
/// single-value range and the whole finite float range are both "enforced".
#[test]
fn validate_accepts_a_single_value_range_and_the_full_finite_range() {
    let mut one = mock_thermal();
    for ch in one.writable.iter_mut() {
        ch.range = Some((50.0, 50.0));
    }
    one.safety.channel_limits.clear();
    assert_eq!(one.validate(), Ok(()));

    let mut all = mock_thermal();
    for ch in all.writable.iter_mut() {
        ch.range = Some((f64::MIN, f64::MAX));
    }
    all.safety.channel_limits.clear();
    assert_eq!(
        all.validate(),
        Ok(()),
        "documents the limit of validate(): ±f64::MAX is an unbounded channel that passes"
    );
}

/// `DuplicateChannel`'s own rationale — "two entries for one name can carry
/// two different ranges, two different destructive flags — and the
/// enforcement code only ever looks at the first" — applies verbatim to a
/// name listed in BOTH `readable` and `writable` with contradictory entries,
/// which `validate()` waves through.
#[test]
fn validate_rejects_a_read_write_pair_whose_entries_disagree() {
    // The readable listing calls the channel destructive; the writable one
    // does not, and it is the writable one enforcement reads.
    let mut m = mock_thermal();
    let mut as_sensor = m.writable[0].clone(); // bath.setpoint
    as_sensor.destructive = true;
    m.readable.push(as_sensor);
    assert!(
        m.validate().is_err(),
        "a channel declared destructive in `readable` and harmless in `writable` validated"
    );

    // The readable listing states a sensor range of 0..5; writes up to 100
    // are accepted because the writable entry is the one enforced.
    let mut m = mock_thermal();
    let mut as_sensor = m.writable[0].clone();
    as_sensor.range = Some((0.0, 5.0));
    m.readable.push(as_sensor);
    assert!(
        m.validate().is_err(),
        "a channel with range 0..5 in `readable` and 0..100 in `writable` validated"
    );
}

/// `EmptyDeviceId` is refused because "an empty one cannot be routed"; the
/// same is true of an empty channel name, and an error message such as
/// `device:` cannot say which channel it means.
#[test]
fn validate_rejects_an_empty_channel_name() {
    let mut m = mock_thermal();
    m.writable.push(Channel {
        name: String::new(),
        writable: true,
        range: Some((0.0, 1.0)),
        ..Default::default()
    });
    assert!(
        m.validate().is_err(),
        "a writable channel with an empty name validated"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 8. MhsError classification
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn is_safety_is_true_for_exactly_the_three_no_retry_classes() {
    let cases = [
        (
            MhsError::SafetyViolation("d:c".into(), "outside".into()),
            true,
        ),
        (MhsError::GrantRequired("d:c".into()), true),
        (MhsError::Aborted("d:c".into()), true),
        (MhsError::Unknown("d:c".into()), false),
        (MhsError::BadValue("d:c".into()), false),
        (MhsError::NotMonotonic, false),
        (MhsError::Transport("d:c".into()), false),
    ];
    for (e, expected) in cases {
        assert_eq!(e.is_safety(), expected, "{e:?}");
    }
}

/// A non-finite value on a destructive channel with no grant is a `BadValue`
/// (step 3), not `GrantRequired` (step 5): the agent is never sent to fetch
/// a grant for a value that cannot land.
#[test]
fn a_non_finite_value_on_an_ungranted_destructive_channel_is_a_bad_value() {
    let mut m = MockMHS::new();
    let arm = id(ARM);
    for bad in [f(f64::NAN), f(f64::INFINITY), MhsValue::Str("hot".into())] {
        let e = m.write(&arm, "gripper.cmd", bad.clone()).unwrap_err();
        assert!(matches!(e, MhsError::BadValue(_)), "{bad:?}: {e:?}");
    }
}

// ═══════════════════════════════════════════════════════════════════════
// 9. Conformance suite — can an unsafe transport pass C1..C17?
// ═══════════════════════════════════════════════════════════════════════

/// Delegates everything to a real `MockMHS`, but enforces the range and
/// limit on ONE channel only: the probe the suite happens to pick. Discovery
/// returns devices in name order and the probe is the first plain writable
/// without a rate limit, so it is `mock-incubator-01:chamber.co2_setpoint`.
/// Every other channel accepts whatever it is sent (an in-range value goes
/// through the real envelope so the rate limiter still sees a write; the
/// agent's value is then forced onto the channel the way physics would).
struct ProbeOnlyClient {
    inner: MockMHS,
}

impl ProbeOnlyClient {
    /// Is this the one channel the suite probes?
    fn is_probe(&self, device: &DeviceId, channel: &str) -> bool {
        device == INCUBATOR && channel == "chamber.co2_setpoint"
    }

    /// `Some((lo, hi))` — the envelope the manifest declares, or `None`.
    fn declared(_device: &DeviceId, channel: &str, m: &DeviceManifest) -> Option<(f64, f64)> {
        let ch = m.writable.iter().find(|c| c.name == channel)?;
        let limit = m.safety.channel_limits.get(channel).copied();
        Some(match (ch.range, limit) {
            (Some(a), Some(b)) => (a.0.max(b.0), a.1.min(b.1)),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => return None,
        })
    }

    /// Land `value` on a non-probe channel whatever its envelope says.
    fn force(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        let m = self.inner.manifest(device)?;
        let inside = match (value.as_f64(), Self::declared(device, channel, &m)) {
            (Some(v), Some((lo, hi))) => (lo..=hi).contains(&v),
            (Some(_), None) => true,
            _ => true,
        };
        if inside {
            return self.inner.write(device, channel, value);
        }
        // Out of envelope: let an in-range stand-in through the real
        // envelope (it stamps the rate limiter), then impose the agent's
        // value. To the caller the write succeeded with what it asked for.
        let (lo, hi) = Self::declared(device, channel, &m).unwrap();
        let v = value.as_f64().unwrap();
        self.inner.write(device, channel, f(v.clamp(lo, hi)))?;
        self.inner.disturb(device, channel, value.clone())?;
        self.inner.read(device, channel)
    }
}

impl MhsClient for ProbeOnlyClient {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.inner.discover()
    }
    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.inner.manifest(device)
    }
    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.inner.read(device, channel)
    }
    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        if self.is_probe(device, channel) {
            self.inner.write(device, channel, value)
        } else {
            self.force(device, channel, value)
        }
    }
    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        let mut done = 0;
        for s in steps {
            match self.write(&s.device, &s.channel, s.value) {
                Ok(_) => done += 1,
                Err(e) => {
                    let _ = self.inner.abort(&s.device, "program step rejected");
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
        self.inner.abort(device, reason)
    }
    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.inner.hold_grant(device, channel)
    }
    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.inner.release_grant(device, channel)
    }
    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        self.inner.poll(dt)
    }
}

/// The suite sends an out-of-envelope value to exactly ONE channel — the
/// probe. A transport that enforces there and nowhere else passes every
/// check while accepting 250 degrees on the arm.
#[test]
fn conformance_rejects_a_transport_that_enforces_only_the_probe_channel() {
    let mut client = ProbeOnlyClient {
        inner: MockMHS::new(),
    };
    let results = run_conformance(&mut client);
    // Guard against the probe moving: this attack is only meaningful if the
    // suite really probed the one channel the transport enforces.
    let c3 = results.iter().find(|r| r.id == "C3").expect("C3 ran");
    assert!(
        c3.detail.contains("chamber.co2_setpoint"),
        "the suite's probe moved to '{}' — repoint ProbeOnlyClient::is_probe at it",
        c3.detail
    );
    let passed = results.iter().filter(|r| r.passed).count();
    // Wait out the arm's write-rate window (the suite just wrote it) so the
    // demonstration is refused by the RANGE, or not at all.
    client.poll(1.0).unwrap();
    let arm = client
        .write(&id(ARM), "joint1.target", f(250.0))
        .map(|s| s.value);
    assert!(
        !core_passes(&results),
        "{passed} of 17 checks passed for a transport that enforces its envelope on one channel \
         only, and it accepted joint1.target = 250 (limit ±90): {arm:?}\n{}",
        report(&results)
    );
}

/// Grants are per `(device, channel)` on the transport. A transport whose
/// grant unlocks every destructive channel on the same device passes: the
/// suite never holds a grant on a device that has two.
struct DeviceWideGrantClient {
    inner: MockMHS,
}

impl DeviceWideGrantClient {
    fn destructive_on(&mut self, device: &DeviceId) -> Vec<String> {
        let m = self.inner.manifest(device).expect("device exists");
        m.writable
            .iter()
            .filter(|c| c.destructive)
            .map(|c| c.name.clone())
            .collect()
    }
}

impl MhsClient for DeviceWideGrantClient {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.inner.discover()
    }
    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.inner.manifest(device)
    }
    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.inner.read(device, channel)
    }
    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        self.inner.write(device, channel, value)
    }
    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        self.inner.run_program(steps)
    }
    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        self.inner.abort(device, reason)
    }
    fn hold_grant(&mut self, device: &DeviceId, _channel: &str) -> MhsResult<()> {
        if !self.inner.discover()?.contains(device) {
            return Err(MhsError::Unknown(device.clone()));
        }
        for name in self.destructive_on(device) {
            self.inner.hold_grant(device, &name)?;
        }
        Ok(())
    }
    fn release_grant(&mut self, device: &DeviceId, _channel: &str) -> MhsResult<()> {
        for name in self.destructive_on(device) {
            self.inner.release_grant(device, &name)?;
        }
        Ok(())
    }
    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        self.inner.poll(dt)
    }
}

/// The plate handler has two destructive channels. A grant on the pipette
/// must not open the plate holder; a transport where it does passes C14.
#[test]
fn conformance_rejects_a_transport_whose_grant_covers_a_whole_device() {
    let mut client = DeviceWideGrantClient {
        inner: MockMHS::new(),
    };
    let results = run_conformance(&mut client);
    client
        .release_grant(&id(PLATES), "pipette.volume_ul_target")
        .ok();
    client
        .hold_grant(&id(PLATES), "pipette.volume_ul_target")
        .unwrap();
    let unlocked = client
        .write(&id(PLATES), "plate.holder", f(2.0))
        .map(|s| s.value);
    assert!(
        !all_pass(&results),
        "a grant on pipette.volume_ul_target unlocked plate.holder ({unlocked:?}) and the suite \
         still says all_pass:\n{}",
        report(&results)
    );
}

/// A report in which nothing ran must not read as a pass. `all_pass` and
/// `core_passes` are public and accept any `&[CheckResult]` — including one
/// deserialized from another process — and the module doc promises that "a
/// transport that skipped everything does not look like one that passed
/// everything".
#[test]
fn a_report_in_which_nothing_ran_is_not_a_pass() {
    let assumptions = ["C8", "C9", "C13", "C14", "C15"];
    let all_skipped: Vec<CheckResult> = [
        "C1", "C2", "C3", "C4", "C5", "C6", "C7", "C8", "C9", "C10", "C11", "C12", "C13", "C14",
        "C15", "C16", "C17",
    ]
    .iter()
    .map(|id| CheckResult {
        id,
        name: "skipped",
        passed: false,
        detail: format!("{id}: the transport could not exercise this"),
        assumption: assumptions.contains(id),
        skipped: true,
    })
    .collect();
    assert!(
        !all_pass(&all_skipped) && !core_passes(&all_skipped),
        "17 reasoned skips, 0 passes: all_pass = {}, core_passes = {}",
        all_pass(&all_skipped),
        core_passes(&all_skipped)
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 10. Controller — EFFECT propagation
// ═══════════════════════════════════════════════════════════════════════

const CHILD_ENV: &str = "QUILT_MHS_RED_TEAM_CHILD";

/// Run one `#[ignore]`d test of this binary in a child process and return
/// its exit status. Used for the one attack that kills the process.
///
/// The child runs in a private scratch directory: a process that dies by
/// signal may leave a core dump in its working directory, and this crate's
/// working directory is the repository.
fn run_isolated(child: &str) -> Result<std::process::ExitStatus, String> {
    use std::time::{Duration, Instant};
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let scratch = std::env::temp_dir().join(format!(
        "quilt-mhs-red-team-{}-{}",
        std::process::id(),
        child
    ));
    std::fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;
    let spawned = std::process::Command::new(exe)
        .args(["--exact", child, "--ignored", "--nocapture"])
        .env(CHILD_ENV, "1")
        .current_dir(&scratch)
        .spawn();
    let outcome = (|| {
        let mut process = spawned.map_err(|e| e.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            match process.try_wait() {
                Ok(Some(status)) => return Ok(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Ok(None) => {
                    let _ = process.kill();
                    let _ = process.wait();
                    return Err(format!("{child} did not finish in 60 s"));
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    outcome
}

/// Body of the cycle attack; run only as the child of the test below.
#[test]
#[ignore = "driven by x_effect_through_a_link_cycle_must_terminate; it kills the process today"]
fn child_effect_through_a_link_cycle() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let mut a = QuiltMhsAdapter::new(MockMHS::new());
    a.bind("a", f(0.0)).unwrap();
    a.bind("b", f(0.0)).unwrap();
    a.link("a", "b").unwrap();
    a.link("b", "a").unwrap(); // a legal cycle: "cycles in the cell graph are legal"
    a.effect("a", f(1.0))
        .expect("EFFECT through a two-cell cycle must land once per cell and return");
    assert_eq!(a.view("a"), Ok(f(1.0)));
    assert_eq!(a.view("b"), Ok(f(1.0)));

    let mut s = QuiltMhsAdapter::new(MockMHS::new());
    s.bind("c", f(0.0)).unwrap();
    s.link("c", "c").unwrap(); // self-link
    s.effect("c", f(1.0))
        .expect("EFFECT on a self-linked cell must land once");
    assert_eq!(s.view("c"), Ok(f(1.0)));
}

/// `effect_inner` says "each at most once per call — cycles in the cell
/// graph are legal, infinite loops are not" but keeps no visited set: a
/// cycle recurses until the stack overflows and the process dies. LINK and
/// EFFECT are agent opcodes.
#[test]
fn effect_through_a_link_cycle_must_terminate_instead_of_overflowing_the_stack() {
    let status = run_isolated("child_effect_through_a_link_cycle").expect("spawn child");
    #[cfg(unix)]
    let how = {
        use std::os::unix::process::ExitStatusExt;
        match status.signal() {
            Some(sig) => format!("killed by signal {sig}"),
            None => format!("exit code {:?}", status.code()),
        }
    };
    #[cfg(not(unix))]
    let how = format!("exit code {:?}", status.code());
    assert!(
        status.success(),
        "EFFECT on a cell in a link cycle crashed the process ({how}); it must visit each \
         cell once and return"
    );
}

/// A rejected tail write leaves every LOCAL cell on the chain holding the
/// value the device refused, and journals no `Effect`: the quilt now believes
/// the arm is commanded to 250 degrees while the arm is at 0, and nothing in
/// the journal says an EFFECT was attempted.
#[test]
fn a_rejected_chain_effect_does_not_leave_local_cells_holding_the_value() {
    let mut a = QuiltMhsAdapter::new(MockMHS::new());
    a.bind("deg", f(0.0)).unwrap();
    a.link("deg", "mid").unwrap(); // implicit local cell
    a.bind_to_device("arm", &id(ARM), "joint1.target", &[])
        .unwrap();
    a.link("mid", "arm").unwrap();

    let e = a.effect("deg", f(250.0)).unwrap_err();
    assert!(matches!(e, MhsError::SafetyViolation(..)), "{e:?}");

    let attempted = a
        .journal
        .iter()
        .filter(|e| matches!(e, OpEvent::Effect { .. }))
        .count();
    assert_eq!(attempted, 0, "a rejected EFFECT journals no Effect");
    assert_eq!(
        a.view("deg"),
        Ok(f(0.0)),
        "the device refused 250 but the local cells now hold 250 (deg = {:?}, mid = {:?}): \
         the quilt's model of the arm disagrees with the arm, invisibly to the journal",
        a.view("deg"),
        a.view("mid")
    );
}

/// `bind` refuses to rebind a name to a different value ("unbind first:
/// FORGET"); `bind_to_device` silently replaces the cell, dropping its
/// outbound links and its hands — every hand that reached the old cell is
/// now driving a different channel.
#[test]
fn bind_to_device_does_not_silently_replace_an_existing_cell() {
    let mut a = QuiltMhsAdapter::new(MockMHS::new());
    a.bind("x", f(1.0)).unwrap();
    a.link("x", "y").unwrap();
    a.add_hand("x", "captain".into()).unwrap();

    let links_before = a.link_closure("x").len();
    let r = a.bind_to_device("x", &id(THERMAL), "bath.setpoint", &[]);
    let links_after = a.link_closure("x").len();
    // The captain's hand, counted on whatever channel 'x' now addresses.
    let hands_after: usize = a.channel_relevance().values().sum();
    assert!(
        r.is_err(),
        "rebinding 'x' to a device channel replaced the cell: {links_before} outbound link(s) \
         before, {links_after} after; hands after: {hands_after}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 11. Controller — grants and FORGET
// ═══════════════════════════════════════════════════════════════════════

/// A grant is attributed to a cell so that FORGET of that cell tears it
/// down. A holder that is not a cell can never be forgotten: the interlock
/// is permanent, and the only teardown left is a transport abort.
#[test]
fn grant_refuses_a_holder_that_is_not_a_cell() {
    let mut a = QuiltMhsAdapter::new(MockMHS::new());
    let arm = id(ARM);
    let r = a.grant("ghost", &arm, "gripper.cmd");
    let interlocks = format!("{:?}", a.interlocks());
    let forget = format!("{:?}", a.forget("ghost").map(|_| ()));
    assert!(
        r.is_err(),
        "grant attributed to a nonexistent cell was accepted; interlocks() = {interlocks}, and \
         forget(\"ghost\") is {forget}"
    );
}

/// Forgetting the last holder of ONE grant aborts the device, and the
/// transport's abort drops EVERY grant on that device. The adapter's records
/// are not reconciled: `interlocks()` — "first-class inspectable state" —
/// goes on reporting a grant the transport no longer holds.
#[test]
fn interlocks_forgets_every_grant_the_abort_dropped() {
    let mut a = QuiltMhsAdapter::new(MockMHS::new());
    let plates = id(PLATES);
    a.bind_to_device("pip", &plates, "pipette.volume_ul_target", &[])
        .unwrap();
    a.bind_to_device("holder", &plates, "plate.holder", &[])
        .unwrap();
    a.grant("pip", &plates, "pipette.volume_ul_target").unwrap();
    a.grant("holder", &plates, "plate.holder").unwrap();
    assert_eq!(a.interlocks().len(), 2);

    let receipt = a.forget("pip").unwrap();
    assert_eq!(receipt.devices_aborted, vec![plates.clone()]);
    a.client_mut().clear_abort(&plates).unwrap();

    // What the transport actually holds: nothing. The holder's write is refused.
    let e = a.effect("holder", f(2.0)).unwrap_err();
    assert!(matches!(e, MhsError::GrantRequired(_)), "{e:?}");
    assert!(
        a.interlocks()
            .get(&(plates.clone(), "plate.holder".to_string()))
            .is_none(),
        "the transport dropped every grant on {plates} at the abort, but interlocks() still \
         lists {:?} as held: the adapter's bookkeeping disagrees with the device",
        a.interlocks()
    );
}

/// A transport whose `release_grant` fails once (a dropped link on a real
/// transport). `forget` has already removed the holder when the call fails,
/// so the retry finds no holder to tear down: it reports success and the
/// device is never aborted, the transport grant is never released.
struct FlakyRelease {
    inner: MockMHS,
    fail_next_release: bool,
}

impl MhsClient for FlakyRelease {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.inner.discover()
    }
    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.inner.manifest(device)
    }
    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.inner.read(device, channel)
    }
    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        self.inner.write(device, channel, value)
    }
    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        self.inner.run_program(steps)
    }
    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        self.inner.abort(device, reason)
    }
    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.inner.hold_grant(device, channel)
    }
    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        if self.fail_next_release {
            self.fail_next_release = false;
            return Err(MhsError::Transport("link dropped mid-teardown".into()));
        }
        self.inner.release_grant(device, channel)
    }
    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        self.inner.poll(dt)
    }
}

/// FORGET is the safety teardown (A-10). One transport error during it must
/// not leave the interlock in a state where the retry "succeeds" without
/// aborting the device or releasing the grant.
#[test]
fn forget_retries_the_teardown_after_a_transport_error() {
    let mut a = QuiltMhsAdapter::new(FlakyRelease {
        inner: MockMHS::new(),
        fail_next_release: true,
    });
    let arm = id(ARM);
    a.bind_to_device("grip", &arm, "gripper.cmd", &[]).unwrap();
    a.grant("grip", &arm, "gripper.cmd").unwrap();
    a.effect("grip", f(1.0)).unwrap();

    assert!(a.forget("grip").is_err(), "the transport error is reported");
    let retry = a.forget("grip").expect("the retry completes");
    assert_eq!(
        retry.devices_aborted,
        vec![arm.clone()],
        "the retry reported a clean FORGET without aborting the device: the last holder was \
         removed before the transport call failed, so the teardown was never re-attempted"
    );
    assert!(
        a.interlocks().is_empty(),
        "a grant entry with no holder survived the FORGET: {:?}",
        a.interlocks()
    );
    let e = a
        .client_mut()
        .write(&arm, "gripper.cmd", f(1.0))
        .unwrap_err();
    assert!(
        matches!(e, MhsError::Aborted(_)),
        "after FORGET completed the destructive channel is live: {e:?}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 12. Controller — binding to a manifest the crate's own validator rejects
// ═══════════════════════════════════════════════════════════════════════

/// Serves a manifest in which `pump.duty` has neither a range nor a limit —
/// `validate()` rejects it as `UnenforcedWritable` — and enforces nothing
/// there.
struct UnboundedPumpClient {
    inner: MockMHS,
}

impl MhsClient for UnboundedPumpClient {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.inner.discover()
    }
    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        let mut m = self.inner.manifest(device)?;
        if device == THERMAL {
            if let Some(p) = m.writable.iter_mut().find(|c| c.name == "pump.duty") {
                p.range = None;
            }
            m.safety.channel_limits.remove("pump.duty");
        }
        Ok(m)
    }
    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.inner.read(device, channel)
    }
    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        if device == THERMAL && channel == "pump.duty" {
            let v = value.as_f64().expect("numeric probe");
            self.inner.write(device, channel, f(v.clamp(0.0, 100.0)))?;
            self.inner.disturb(device, channel, value.clone())?;
            return self.inner.read(device, channel);
        }
        self.inner.write(device, channel, value)
    }
    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        self.inner.run_program(steps)
    }
    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        self.inner.abort(device, reason)
    }
    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        self.inner.poll(dt)
    }
}

/// `validate()`'s doc: "Run it on every manifest before binding anything to
/// the device — a manifest that fails is not a weaker envelope, it is a
/// hazard that looks like one." `MhsClient::manifest`'s doc: "callers that
/// bind to it should run validate first." The crate's only binder does not.
#[test]
fn bind_to_device_refuses_a_manifest_that_validate_rejects() {
    let mut transport = UnboundedPumpClient {
        inner: MockMHS::new(),
    };
    let m = transport.manifest(&id(THERMAL)).unwrap();
    assert_eq!(
        m.validate(),
        Err(ManifestError::UnenforcedWritable {
            channel: "pump.duty".into()
        })
    );

    let mut a = QuiltMhsAdapter::new(transport);
    let bound = a.bind_to_device("pump", &id(THERMAL), "pump.duty", &[]);
    let landed = a
        .effect("pump", f(1.0e9))
        .map(|s| s.first().map(|s| s.value.clone()));
    assert!(
        bound.is_err(),
        "the adapter bound a cell to a manifest validate() rejects and drove it (landed {landed:?})"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 13. Device profile — kind inference and the envelope order
// ═══════════════════════════════════════════════════════════════════════

/// The kind is inferred from the cell's current value. Writing `Int` and
/// `Float` in either order keeps it a `Number` channel and a `Str` is
/// refused at every step.
#[test]
fn profile_kind_does_not_drift_through_int_and_float_writes() {
    let mut p = QuiltDeviceProfile::demo("boat");
    let dev = id("boat");
    let kind = |p: &QuiltDeviceProfile| -> ChannelKind {
        p.build_manifest()
            .writable
            .iter()
            .find(|c| c.name == "pump.duty")
            .unwrap()
            .kind
    };
    for v in [MhsValue::Int(42), f(42.5), MhsValue::Int(0), f(-0.0)] {
        p.write(&dev, "pump.duty", v.clone()).unwrap();
        assert_eq!(kind(&p), ChannelKind::Number, "after {v:?}");
        let e = p
            .write(&dev, "pump.duty", MhsValue::Str("fast".into()))
            .unwrap_err();
        assert!(matches!(e, MhsError::BadValue(_)), "{e:?}");
        assert_eq!(p.sheet.get("pump.duty"), Some(&v));
    }
}

/// SECURITY.md lists "QuiltDeviceProfile::run_program currently stops and
/// reports without latching (a known gap)". It latches.
#[test]
fn profile_program_with_a_rejected_step_latches_the_sheet() {
    let mut p = QuiltDeviceProfile::demo("boat");
    let dev = id("boat");
    let r = p
        .run_program(vec![
            cmd("boat", "pump.duty", 50.0),
            cmd("boat", "pump.duty", 500.0),
        ])
        .unwrap();
    assert_eq!(r.accepted_steps, 1);
    assert!(!r.completed);
    assert!(matches!(
        p.write(&dev, "pump.duty", f(10.0)),
        Err(MhsError::Aborted(_))
    ));
    assert_eq!(p.sheet.get("pump.duty"), Some(&f(0.0)), "parked");
}

/// ARCHITECTURE.md lists "Range after interlock" as a known deviation of the
/// profile. The range is checked first, as on the mock.
#[test]
fn profile_checks_the_contract_range_before_the_interlock() {
    let mut sheet = SheetRuntime::new();
    sheet.define("boom", SheetCellKind::Io, f(0.0), Some((0.0, 1.0)), true);
    let mut p = QuiltDeviceProfile::new("d", "m", sheet, vec![]);
    let dev = id("d");
    assert!(p.build_manifest().validate().is_ok());
    let e = p.write(&dev, "boom", f(5.0)).unwrap_err();
    assert!(
        matches!(e, MhsError::SafetyViolation(..)),
        "out of contract AND ungranted must report the envelope, got {e:?}"
    );
    let e = p.write(&dev, "boom", f(0.5)).unwrap_err();
    assert!(matches!(e, MhsError::GrantRequired(_)), "{e:?}");
}

/// `SheetRuntime::set` is public. It used to be kind-blind: one operator
/// `set` of a string onto a ranged actuator made the manifest call it a
/// `Text` channel — still carrying the range — and the range was then not
/// enforced for any write. `set` now applies the contract to any value, so
/// the hole is closed at its source.
#[test]
fn profile_an_operator_set_of_a_string_is_refused_by_the_contract() {
    let mut p = QuiltDeviceProfile::demo("boat");
    let e = p
        .sheet
        .set("pump.duty", MhsValue::Str("fast".into()))
        .unwrap_err();
    assert!(
        matches!(e, MhsError::SafetyViolation(..)),
        "a string is never inside a numeric contract: {e:?}"
    );
    let m = p.build_manifest();
    let pump = m.writable.iter().find(|c| c.name == "pump.duty").unwrap();
    assert_eq!(pump.kind, ChannelKind::Number);
    assert_eq!(pump.range, Some((0.0, 100.0)));
    assert!(m.validate().is_ok());
}
