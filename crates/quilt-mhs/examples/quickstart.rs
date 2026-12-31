//! The README story, in code: a quilt adapter drives the mock lab through
//! the 5+1 opcodes — BIND, EFFECT, VIEW, TICK, and FORGET.
//!
//! Run it: `cargo run -p quilt-mhs --example quickstart`
//!
//! Two things to notice. Safety is the *device's* job: a 150 degC setpoint
//! is refused by the bath's envelope (0..100), not by the agent's manners.
//! And TICK is the machine's own control loop: the setpoint lands at once,
//! but the bath temperature only relaxes toward it when time passes
//! (20 s time constant on the mock bath).

use quilt_mhs::mhs::types::{MhsError, MhsValue};
use quilt_mhs::{MockMHS, QuiltMhsAdapter};

/// A value as a person reads it: `Float(65.0)` prints as `65.0`.
fn show(value: &MhsValue) -> String {
    value.to_json().to_string()
}

/// A temperature to one decimal: the bath relaxes along an exponential,
/// and all seventeen digits of it say nothing a learner needs.
fn deg(value: &MhsValue) -> String {
    format!("{:.1}", value.as_f64().unwrap_or(f64::NAN))
}

fn main() -> Result<(), MhsError> {
    // The adapter is generic over any `MhsClient`; the mock lab is the
    // one transport that runs today. Swapping in a wire client, an
    // audited transport or the real SDK changes this line and nothing else.
    let mut quilt = QuiltMhsAdapter::new(MockMHS::new());

    // BIND: a quilt cell becomes the address of a device channel. The
    // manifest is fetched and validated first, so a device or channel that
    // does not exist fails here rather than at the first write.
    let bath = "mock-thermal-01".to_string();
    quilt.bind_to_device("bath", &bath, "bath.setpoint", &[])?;
    quilt.bind_to_device("temp", &bath, "bath.temperature", &[])?;
    println!("devices on the transport: {:?}", quilt.discover()?);
    println!("bath starts at {} degC", deg(&quilt.view("temp")?));

    // EFFECT: write the setpoint. It lands immediately.
    quilt.effect("bath", MhsValue::Float(65.0))?;
    println!("setpoint is now {} degC", show(&quilt.view("bath")?));

    // TICK: advance the clock 10 s and run the device's own loop. The bath
    // has moved about 39% of the way to the setpoint (1 - e^(-10/20)).
    let t = quilt.tick(10.0)?;
    println!(
        "after TICK 10 s (clock at {t} s), bath is {} degC",
        deg(&quilt.view("temp")?)
    );

    // The envelope, enforced by the device: 150 is outside 0..100. The
    // write is refused, the device is unchanged, and the error says which
    // limit fired. `is_safety()` marks the errors an agent must not retry.
    let err = quilt.effect("bath", MhsValue::Float(150.0)).unwrap_err();
    println!("EFFECT 150 degC refused -> {err}");
    println!(
        "  is_safety = {}; setpoint still {} degC",
        err.is_safety(),
        show(&quilt.view("bath")?)
    );

    // FORGET: remove a cell and every trace of it. `bath` holds no
    // interlock grant, so nothing is torn down here; see `interlocks.rs`
    // for the case where forgetting a cell parks a machine.
    let receipt = quilt.forget("bath")?;
    println!("FORGET bath -> {receipt:?}");
    println!(
        "VIEW bath afterwards -> {}",
        quilt.view("bath").unwrap_err()
    );

    Ok(())
}
