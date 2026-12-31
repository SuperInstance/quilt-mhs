//! Define a device two ways: in Rust with `SimDevice::new(..).with_lag(..)`,
//! and from a JSON string a vendor wrote (`mhs::file::parse_device`).
//!
//! Run it: `cargo run -p quilt-mhs --example define_a_device`
//!
//! Both paths end in the same `SimDevice`, built through the same checks —
//! the manifest must validate, every state key must name a declared channel,
//! every value must be of its channel's kind — and both run on the same
//! `Lab`, so the whole crate (adapter, conformance suite, scenarios) drives
//! a device nobody compiled in exactly as it drives the mock.

use quilt_mhs::mhs::file::parse_device;
use quilt_mhs::mhs::sim::{Lab, SimDevice};
use quilt_mhs::mhs::types::*;
use quilt_mhs::{MhsClient, QuiltMhsAdapter};
use std::collections::BTreeMap;
use std::fmt::Display;

/// A magnetic stirrer as a vendor writes it: the manifest (the reference
/// file), the initial state and the first-order link from speed to target.
/// `rpm.target` is deliberately absent from `state`: a ranged writable left
/// out starts parked (zero, inside 0..300).
const STIRRER_JSON: &str = r#"
{
  "manifest": {
    "device_id": "stirrer-01",
    "model": "Stirrer S1",
    "firmware": "1.0.0",
    "tags": ["300 rpm is the ceiling with a 50 mL beaker."],
    "readable": [{ "name": "rpm",        "unit": "rpm", "writable": false, "range": [0.0, 300.0] }],
    "writable": [{ "name": "rpm.target", "unit": "rpm", "writable": true,  "range": [0.0, 300.0] }],
    "safety": { "channel_limits": {}, "max_write_rate_hz": {},
                "destructive_requires_grant": true, "abort_supported": true },
    "transport": "mock"
  },
  "state": { "rpm": 0.0 },
  "lag": [{ "actual": "rpm", "source": "rpm.target", "tau_s": 1.5 }]
}
"#;

/// The same manifest, built in Rust. Every writable number channel needs a
/// `range` or a `channel_limits` entry, or `validate()` — which
/// `SimDevice::new` runs — refuses the device.
fn stirrer_manifest() -> DeviceManifest {
    let channel = |name: &str, writable: bool| Channel {
        name: name.to_string(),
        unit: Some("rpm".to_string()),
        writable,
        range: Some((0.0, 300.0)),
        ..Default::default()
    };
    DeviceManifest {
        device_id: "stirrer-01".into(),
        model: "Stirrer S1".into(),
        firmware: "1.0.0".into(),
        tags: vec!["300 rpm is the ceiling with a 50 mL beaker.".into()],
        readable: vec![channel("rpm", false)],
        writable: vec![channel("rpm.target", true)],
        safety: SafetyEnvelope {
            channel_limits: BTreeMap::new(),
            max_write_rate_hz: BTreeMap::new(),
            destructive_requires_grant: true,
            abort_supported: true,
        },
        transport: "mock".into(),
    }
}

fn stirrer_in_rust() -> MhsResult<SimDevice> {
    let state = BTreeMap::from([("rpm".to_string(), MhsValue::Float(0.0))]);
    // `new` checks the manifest and the state before anything is served;
    // `with_lag` adds the first-order link, builder style.
    SimDevice::new(stirrer_manifest(), state)?.with_lag("rpm", "rpm.target", 1.5)
}

/// One printed line: a label, then what happened.
fn say(label: &str, value: impl Display) {
    println!("{label:<28} -> {value}");
}

/// Put `device` on an otherwise empty lab and drive it like any other.
fn drive(label: &str, device: SimDevice) -> MhsResult<()> {
    let mut lab = Lab::empty();
    lab.add_device(device)?;
    let id = "stirrer-01".to_string();
    let stirrer = lab.device(&id).unwrap();
    let parked = stirrer.value("rpm.target").unwrap().to_json();
    println!(
        "--- {label}: devices = {:?}, rpm.target starts at {parked}",
        lab.discover()?
    );
    let mut quilt = QuiltMhsAdapter::new(lab);
    quilt.bind_to_device("speed", &id, "rpm", &[])?;
    quilt.bind_to_device("target", &id, "rpm.target", &[])?;
    quilt.effect("target", MhsValue::Float(200.0))?;
    say("target 200, speed right away", rpm(&quilt.view("speed")?));
    quilt.tick(3.0)?; // two time constants: 200 * (1 - e^-2) = 172.9 rpm
    say("TICK 3 s, speed now", rpm(&quilt.view("speed")?));
    let refused = quilt.effect("target", MhsValue::Float(400.0));
    say("target 400", refused.unwrap_err());
    Ok(())
}

/// A speed to one decimal: the stirrer relaxes along an exponential, and
/// all seventeen digits of it say nothing a learner needs.
fn rpm(value: &MhsValue) -> String {
    format!("{:.1} rpm", value.as_f64().unwrap_or(f64::NAN))
}

fn main() -> MhsResult<()> {
    drive("built in Rust", stirrer_in_rust()?)?;
    drive("parsed from JSON", parse_device(STIRRER_JSON)?)?;
    // And the two are the same device, member for member.
    let (rust, json) = (stirrer_in_rust()?, parse_device(STIRRER_JSON)?);
    let rpm_of = |device: &SimDevice| device.value("rpm").unwrap().to_json();
    assert_eq!(rpm_of(&rust), rpm_of(&json));
    println!(
        "same manifest: {}, same rpm: {} in both",
        rust.manifest() == json.manifest(),
        rpm_of(&rust)
    );
    Ok(())
}
