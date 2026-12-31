//! Inter-quilt federation: two quilt runtimes operating each other through
//! MHS-shaped messages.
//!
//! Run it: `cargo run -p quilt-mhs --example federation`
//!
//! `FederationPair::demo()` wires two quilt sheets together, crossed: the
//! controller `a` holds a link to sheet **B** and the controller `b` a link
//! to sheet **A**. Each runtime sees the other only as an MHS device — the
//! sheet's cells are its channels and its cell contracts are the enforced
//! limits — which is exactly what an external agent (Claude, another
//! fleet) would see. The link is in-process today; a real transport
//! replaces the body of `FederationLink`'s methods and nothing else.

use quilt_mhs::device::federation::{FederationPair, PairSide};
use quilt_mhs::mhs::types::{MhsError, MhsValue};
use std::fmt::Display;

/// One printed line: a label, then what happened.
fn say(label: &str, value: impl Display) {
    println!("{label:<30} -> {value}");
}

/// A cell's value on sheet B (`on_a`: sheet A), read directly —
/// operator-side, with no link in between.
fn on_b(pair: &FederationPair, name: &str) -> String {
    pair.sheet(PairSide::B)
        .sheet
        .get(name)
        .unwrap()
        .to_json()
        .to_string()
}

fn on_a(pair: &FederationPair, name: &str) -> String {
    pair.sheet(PairSide::A)
        .sheet
        .get(name)
        .unwrap()
        .to_json()
        .to_string()
}

fn main() -> Result<(), MhsError> {
    let mut pair = FederationPair::demo();
    let (a, b) = ("quilt-A".to_string(), "quilt-B".to_string());

    // A discovers B's runtime as a device and reads its manifest: the
    // sheet's IO cells are its writable channels.
    let devices = format!("{:?}", pair.a.discover()?);
    say("a discovers", devices);
    let manifest = pair.a.manifest(&b)?;
    let writable: Vec<&str> = manifest.writable.iter().map(|c| c.name.as_str()).collect();
    say("quilt-B's writable channels", format!("{writable:?}"));

    // A binds a quilt cell to a cell of B's sheet and drives it. The write
    // crosses the link; the value lands on B's sheet.
    pair.a
        .bind_to_device("b.throttle", &b, "engine.throttle", &[])?;
    pair.a.effect("b.throttle", MhsValue::Float(40.0))?;
    say("sheet B engine.throttle", on_b(&pair, "engine.throttle"));

    // The envelope is enforced by B, not by A's politeness: 150% is outside
    // the throttle contract of 0..100 and B refuses it.
    let too_much = pair.a.effect("b.throttle", MhsValue::Float(150.0));
    say("throttle 150", too_much.unwrap_err());

    // A destructive cell needs an interlock grant across the link too.
    pair.a.bind_to_device("b.scram", &b, "engine.scram", &[])?;
    let refused = pair.a.effect("b.scram", MhsValue::Bool(true)).unwrap_err();
    say("scram without a grant", refused);
    pair.a.grant("b.scram", &b, "engine.scram")?;
    pair.a.effect("b.scram", MhsValue::Bool(true))?;
    say("scram with a grant: sheet B", on_b(&pair, "engine.scram"));

    // FORGET the cell that holds the grant. It was the last holder, so the
    // adapter aborts B: the runtime latches, parks its ranged IO cells (the
    // throttle goes to 0) and refuses every further write until an operator
    // clears it.
    let receipt = pair.a.forget("b.scram")?;
    let aborted = format!("{:?}", receipt.devices_aborted);
    say("FORGET b.scram: devices aborted", aborted);
    say(
        "sheet B engine.throttle now",
        on_b(&pair, "engine.throttle"),
    );
    let after = pair.a.effect("b.throttle", MhsValue::Float(10.0));
    say("throttle 10 after the FORGET", after.unwrap_err());

    // The pairing is symmetric: `b` drives sheet A the same way, and A is
    // untouched by what happened to B.
    pair.b.bind_to_device("a.pump", &a, "pump.duty", &[])?;
    pair.b.effect("a.pump", MhsValue::Float(25.0))?;
    say("sheet A pump.duty, driven by b", on_a(&pair, "pump.duty"));
    Ok(())
}
