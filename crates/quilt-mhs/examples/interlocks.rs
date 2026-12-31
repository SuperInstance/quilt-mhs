//! Interlocks: a destructive channel needs an explicit grant, and FORGET
//! tears the grant down safely.
//!
//! Run it: `cargo run -p quilt-mhs --example interlocks`
//!
//! The mock arm's `gripper.cmd` is destructive (a full close can crush a
//! sample), so the device refuses to write it unless an interlock grant is
//! held. A grant belongs to a live quilt cell, which is what makes it
//! forgettable: when the last cell holding a grant is FORGOTTEN, the
//! adapter releases the grant and ABORTS the device — it latches, parks
//! its channels, and refuses every further write until an operator clears
//! it.

use quilt_mhs::mhs::types::{MhsError, MhsValue};
use quilt_mhs::{MhsClient, MockMHS, QuiltMhsAdapter};
use std::fmt::Display;

/// One printed line: a label, then what happened.
fn say(label: &str, value: impl Display) {
    println!("{label:<34} -> {value}");
}

fn show(value: &MhsValue) -> String {
    value.to_json().to_string()
}

/// The grants the adapter holds, as one string.
fn interlocks(quilt: &QuiltMhsAdapter<MockMHS>) -> String {
    format!("{:?}", quilt.interlocks())
}

fn main() -> Result<(), MhsError> {
    let mut quilt = QuiltMhsAdapter::new(MockMHS::new());
    let arm = "mock-arm-01".to_string();
    quilt.bind_to_device("gripper", &arm, "gripper.cmd", &[])?;

    // Envelope before interlock: an out-of-range value is wrong no matter
    // who is asking, so it is a SafetyViolation even without a grant.
    let refused = quilt.effect("gripper", MhsValue::Float(1.5)).unwrap_err();
    say("1.5 on gripper.cmd, no grant", refused);
    // In range but destructive: the device wants a grant first.
    let refused = quilt.effect("gripper", MhsValue::Float(1.0)).unwrap_err();
    say("1.0 on gripper.cmd, no grant", refused);
    say("interlocks() before the grant", interlocks(&quilt));

    // Take the grant, attributed to the `gripper` cell, then write.
    quilt.grant("gripper", &arm, "gripper.cmd")?;
    say("interlocks() with the grant", interlocks(&quilt));
    let sample = quilt.effect("gripper", MhsValue::Float(1.0))?.remove(0);
    let landed = format!("accepted, {} at t={}", show(&sample.value), sample.t);
    say("1.0 on gripper.cmd, with grant", landed);

    // FORGET the cell that holds the grant. It was the last holder, so the
    // adapter releases the grant and aborts the arm. The receipt says so.
    let receipt = quilt.forget("gripper")?;
    let torn_down = format!(
        "{}, devices aborted: {:?}",
        receipt.grants_released, receipt.devices_aborted
    );
    say("FORGET gripper: grants released", torn_down);
    say("interlocks() after the FORGET", interlocks(&quilt));

    // The abort parked the arm: every ranged writable went to its park
    // value (zero inside a symmetric range). Reads still work — an operator
    // can inspect a latched machine — but a write to ANY channel on the
    // device is refused with `Aborted`, not `GrantRequired`.
    let lab = quilt.client_mut();
    for channel in ["gripper.cmd", "joint1.target"] {
        let parked = show(&lab.read(&arm, channel)?.value);
        say(&format!("parked: {channel}"), parked);
    }
    let write = lab.write(&arm, "joint1.target", MhsValue::Float(10.0));
    say("write after the abort", write.unwrap_err());

    // Only an operator unlatches a device, and that is a method on the lab
    // itself, not on the `MhsClient` trait an agent talks to. Clearing the
    // latch does not un-park anything.
    lab.clear_abort(&arm)?;
    let still = show(&lab.read(&arm, "joint1.target")?.value);
    say("operator cleared the latch; joint1", still);
    Ok(())
}
