//! Preflight a write before making it, then break the laser lock on purpose
//! with fault injection.
//!
//! Run it: `cargo run -p quilt-mhs --example preflight_and_faults`
//!
//! `preflight` asks "would the device accept this value on this channel?"
//! without touching the device. On the mock lab it runs the device's real
//! envelope check with the grants actually held, so it also sees the write
//! rate and the abort latch. It is a prediction, never a permission: the
//! write itself decides.
//!
//! `disturb` is the other kind of call — operator-side physics. It sets a
//! channel without asking the envelope, the write rate or the interlock,
//! because a lock that breaks does not ask permission either. It reaches
//! readable channels (`lock.state`), the ones no command could write, and
//! it is journaled as its own entry so the world's doing is never mistaken
//! for the agent's. No agent-facing surface exposes it.

use quilt_mhs::mhs::mock::JournalEntry;
use quilt_mhs::mhs::types::{MhsError, MhsResult, MhsValue};
use quilt_mhs::{MhsClient, MockMHS};
use std::fmt::Display;

/// One printed line: a label, then what happened.
fn say(label: &str, value: impl Display) {
    println!("{label:<26} -> {value}");
}

/// Preflight `value` on `device:channel` and print the verdict.
fn ask(lab: &mut MockMHS, what: &str, device: &String, channel: &str, value: f64) -> MhsResult<()> {
    let report = lab.preflight(device, channel, MhsValue::Float(value))?;
    let verdict = format!(
        "accepted={} grant={} violations={:?}",
        report.accepted, report.requires_grant, report.violations
    );
    say(what, verdict);
    Ok(())
}

/// The laser's lock channels, read back from the device.
fn lock(lab: &mut MockMHS, laser: &String) -> MhsResult<String> {
    let state = lab.read(laser, "lock.state")?.value.to_json();
    let error = lab.read(laser, "lock.error_hz")?.value.to_json();
    Ok(format!("lock.state = {state}, lock.error_hz = {error}"))
}

fn main() -> Result<(), MhsError> {
    let mut lab = MockMHS::new();
    let arm = "mock-arm-01".to_string();
    let laser = "mock-laser-01".to_string();

    // A destructive channel, before and after a grant. The value is fine
    // both times, so `accepted` is true both times; `requires_grant`
    // describes the channel and stays true with the grant held.
    ask(&mut lab, "gripper 1.0, no grant", &arm, "gripper.cmd", 1.0)?;
    lab.hold_grant(&arm, "gripper.cmd")?;
    ask(&mut lab, "gripper 1.0, granted", &arm, "gripper.cmd", 1.0)?;
    // Out of range: refused whatever grants are held, with the reason.
    ask(&mut lab, "gripper 5.0, granted", &arm, "gripper.cmd", 5.0)?;

    // The write rate: `joint1.target` takes at most 10 commands per second,
    // and a preflight right after a write on it reports the rate violation
    // exactly as a second write would — the clock has not moved.
    lab.write(&arm, "joint1.target", MhsValue::Float(10.0))?;
    ask(&mut lab, "joint 20, too soon", &arm, "joint1.target", 20.0)?;

    // After an abort there is no verdict to give: the device refuses
    // everything, and the preflight says so with the same error a write gets.
    lab.abort(&arm, "operator: door open")?;
    let verdict = lab.preflight(&arm, "joint1.target", MhsValue::Float(20.0));
    say("joint 20, after abort", verdict.unwrap_err());

    // Fault injection: first the world locks the laser, then a mechanical
    // bump throws it out of lock. `lock.state` and `lock.error_hz` are
    // read-only for any agent; the world reaches them anyway, and reading
    // them back shows the new values.
    lab.disturb(&laser, "lock.state", MhsValue::Float(2.0))?;
    println!("\nlocked: {}", lock(&mut lab, &laser)?);
    lab.disturb(&laser, "lock.state", MhsValue::Float(0.0))?;
    lab.disturb(&laser, "lock.error_hz", MhsValue::Float(300.0))?;
    println!("bumped: {}", lock(&mut lab, &laser)?);

    // The lab's journal is its flight recorder. The disturbance has an
    // entry of its own, distinct from every `Write` an agent made.
    let disturbs = lab
        .journal
        .iter()
        .filter(|e| matches!(e, JournalEntry::Disturb { .. }));
    for entry in disturbs {
        println!("journal: {entry:?}");
    }
    Ok(())
}
