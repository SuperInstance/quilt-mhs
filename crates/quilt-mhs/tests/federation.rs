//! Inter-quilt federation: two quilt runtimes operating each other
//! through MHS-shaped messaging — runtime A's controller drives runtime
//! B's sheet, and symmetrically. This is the same surface an external
//! agent (Claude, another fleet) would use against a quilt substrate.
//!
//! The last three tests pin the substrate's value-kind safety: the device
//! side of the link refuses values of the wrong shape before they reach
//! the sheet, exactly as the mock transport does.

use quilt_mhs::device::federation::{FederationLink, FederationPair, PairSide};
use quilt_mhs::device::QuiltDeviceProfile;
use quilt_mhs::mhs::types::*;
use quilt_mhs::MhsClient;
use std::sync::{Arc, Mutex};

#[test]
fn a_discovers_and_drives_b() {
    let mut pair = FederationPair::demo();
    // A discovers B's runtime as an MHS device
    let devices = pair.a.discover().unwrap();
    assert_eq!(devices, vec!["quilt-B".to_string()]);

    // A reads B's manifest — cells appear as channels, contracts as limits
    let m = pair.a.manifest(&"quilt-B".to_string()).unwrap();
    assert!(
        m.writable.iter().any(|c| c.name == "pump.duty"),
        "IO cell exposed writable"
    );
    assert!(
        m.safety.channel_limits.contains_key("pump.duty"),
        "contract becomes enforced limit"
    );

    // A binds a cell to B's pump and effects it
    pair.a
        .bind_to_device(
            "b.pump",
            &"quilt-B".to_string(),
            "pump.duty",
            &["captain.a".to_string()],
        )
        .unwrap();
    let samples = pair.a.effect("b.pump", MhsValue::Float(60.0)).unwrap();
    assert_eq!(samples.len(), 1);
    // B's sheet actually changed — the write crossed the federation link
    assert_eq!(
        pair.sheet(PairSide::B).sheet.get("pump.duty"),
        Some(&MhsValue::Float(60.0))
    );

    // A views B's sensor telemetry
    pair.a
        .bind_to_device("b.bilge", &"quilt-B".to_string(), "bilge.depth", &[])
        .unwrap();
    let v = pair.a.view("b.bilge").unwrap();
    assert_eq!(v, MhsValue::Float(0.12));
}

#[test]
fn envelope_enforced_across_the_link() {
    let mut pair = FederationPair::demo();
    pair.a
        .bind_to_device("b.pump", &"quilt-B".to_string(), "pump.duty", &[])
        .unwrap();
    // out-of-contract write rejected BY B, not by A's politeness
    let e = pair.a.effect("b.pump", MhsValue::Float(150.0)).unwrap_err(); // contract 0..100
    assert!(matches!(e, MhsError::SafetyViolation(..)));
    assert_eq!(
        pair.sheet(PairSide::B).sheet.get("pump.duty"),
        Some(&MhsValue::Float(0.0)),
        "B unchanged"
    );
}

#[test]
fn destructive_cells_need_interlock_across_the_link() {
    let mut pair = FederationPair::demo();
    pair.a
        .bind_to_device("b.scram", &"quilt-B".to_string(), "engine.scram", &[])
        .unwrap();
    let e = pair.a.effect("b.scram", MhsValue::Bool(true)).unwrap_err();
    assert!(matches!(e, MhsError::GrantRequired(_)));
    pair.a
        .grant("b.scram", &"quilt-B".to_string(), "engine.scram")
        .unwrap();
    pair.a.effect("b.scram", MhsValue::Bool(true)).unwrap();
    assert_eq!(
        pair.sheet(PairSide::B).sheet.get("engine.scram"),
        Some(&MhsValue::Bool(true))
    );
}

#[test]
fn forget_parks_the_federated_runtime() {
    let mut pair = FederationPair::demo();
    pair.a
        .bind_to_device(
            "b.scram",
            &"quilt-B".to_string(),
            "engine.scram",
            &["hand.a".to_string()],
        )
        .unwrap();
    pair.a
        .grant("b.scram", &"quilt-B".to_string(), "engine.scram")
        .unwrap();

    // drive something first so we can see the park
    pair.a
        .bind_to_device("b.throttle", &"quilt-B".to_string(), "engine.throttle", &[])
        .unwrap();
    pair.a.effect("b.throttle", MhsValue::Float(40.0)).unwrap();

    // FORGET the interlock-holding cell → last grant → B aborts and parks
    let receipt = pair.a.forget("b.scram").unwrap();
    assert_eq!(receipt.devices_aborted, vec!["quilt-B".to_string()]);
    // parked: ranged IO cells driven to contract floor
    assert_eq!(
        pair.sheet(PairSide::B).sheet.get("engine.throttle"),
        Some(&MhsValue::Float(0.0))
    );
    // latched: further writes refused
    let e = pair
        .a
        .effect("b.throttle", MhsValue::Float(10.0))
        .unwrap_err();
    assert!(matches!(e, MhsError::Aborted(_)));
}

#[test]
fn federation_is_symmetric() {
    let mut pair = FederationPair::demo();
    // A → B ...
    pair.a
        .bind_to_device("b.pump", &"quilt-B".to_string(), "pump.duty", &[])
        .unwrap();
    pair.a.effect("b.pump", MhsValue::Float(25.0)).unwrap();
    // ... and B → A in the same session
    pair.b
        .bind_to_device("a.throttle", &"quilt-A".to_string(), "engine.throttle", &[])
        .unwrap();
    pair.b.effect("a.throttle", MhsValue::Float(55.0)).unwrap();
    assert_eq!(
        pair.sheet(PairSide::B).sheet.get("pump.duty"),
        Some(&MhsValue::Float(25.0))
    );
    assert_eq!(
        pair.sheet(PairSide::A).sheet.get("engine.throttle"),
        Some(&MhsValue::Float(55.0))
    );
}

// A channel's kind is inferred from the cell's current value — the same
// inference `build_manifest` publishes — and the profile refuses values of
// the wrong shape before they reach the sheet. Before this check the
// substrate relied on `SheetRuntime::set`, which only range-checks numeric
// values, so `Str("fast")` on `pump.duty` was accepted and stored.
#[test]
fn substrate_refuses_values_of_the_wrong_kind() {
    let mut pair = FederationPair::demo();
    // the manifest B publishes names the kinds we are about to test against
    let m = pair.a.manifest(&"quilt-B".to_string()).unwrap();
    let pump = m.writable.iter().find(|c| c.name == "pump.duty").unwrap();
    assert_eq!(pump.kind, ChannelKind::Number);
    let scram = m
        .writable
        .iter()
        .find(|c| c.name == "engine.scram")
        .unwrap();
    assert_eq!(scram.kind, ChannelKind::Bool);

    pair.a
        .bind_to_device("b.pump", &"quilt-B".to_string(), "pump.duty", &[])
        .unwrap();

    // a Str on a Number channel is a BadValue, and B's sheet is unchanged
    let e = pair
        .a
        .effect("b.pump", MhsValue::Str("fast".into()))
        .unwrap_err();
    assert!(
        matches!(e, MhsError::BadValue(_)),
        "Str on a Number channel must be BadValue, got {e:?}"
    );
    assert_eq!(
        pair.sheet(PairSide::B).sheet.get("pump.duty"),
        Some(&MhsValue::Float(0.0)),
        "rejected write must leave the sheet unchanged"
    );

    // non-finite numbers are refused as BadValue too (pump.duty has a
    // range, but the check must not depend on one)
    for bad in [MhsValue::Float(f64::NAN), MhsValue::Float(f64::INFINITY)] {
        let e = pair.a.effect("b.pump", bad.clone()).unwrap_err();
        assert!(
            matches!(e, MhsError::BadValue(_)),
            "{bad:?} must be BadValue, got {e:?}"
        );
    }
    assert_eq!(
        pair.sheet(PairSide::B).sheet.get("pump.duty"),
        Some(&MhsValue::Float(0.0)),
        "sheet unchanged after non-finite refusals"
    );

    // an Int is a perfectly good number
    pair.a.effect("b.pump", MhsValue::Int(60)).unwrap();
    assert_eq!(
        pair.sheet(PairSide::B).sheet.get("pump.duty"),
        Some(&MhsValue::Int(60))
    );
}

// `engine.scram` is a Bool-kind channel: a Bool lands under a grant, a
// Float never does. Value sanity is checked before the interlock, so the
// Float is reported as BadValue even with no grant held — the agent is not
// sent off to fetch a grant for a value that would be refused anyway.
#[test]
fn bool_channel_accepts_only_bools() {
    let mut pair = FederationPair::demo();
    pair.a
        .bind_to_device("b.scram", &"quilt-B".to_string(), "engine.scram", &[])
        .unwrap();

    // no grant: wrong kind wins over the interlock
    let e = pair.a.effect("b.scram", MhsValue::Float(1.0)).unwrap_err();
    assert!(
        matches!(e, MhsError::BadValue(_)),
        "Float on a Bool channel without a grant, got {e:?}"
    );
    // no grant: the right kind is still interlock-gated
    let e = pair.a.effect("b.scram", MhsValue::Bool(true)).unwrap_err();
    assert!(
        matches!(e, MhsError::GrantRequired(_)),
        "Bool on a destructive channel without a grant, got {e:?}"
    );

    pair.a
        .grant("b.scram", &"quilt-B".to_string(), "engine.scram")
        .unwrap();
    let e = pair.a.effect("b.scram", MhsValue::Float(1.0)).unwrap_err();
    assert!(
        matches!(e, MhsError::BadValue(_)),
        "Float on a Bool channel under a grant, got {e:?}"
    );
    assert_eq!(
        pair.sheet(PairSide::B).sheet.get("engine.scram"),
        Some(&MhsValue::Bool(false)),
        "sheet unchanged after rejected Float"
    );

    // the right kind under the grant lands
    pair.a.effect("b.scram", MhsValue::Bool(true)).unwrap();
    assert_eq!(
        pair.sheet(PairSide::B).sheet.get("engine.scram"),
        Some(&MhsValue::Bool(true))
    );
}

// The profile's manifest and its write check read the same kind, so a
// cell can never be pushed to a different kind through the MHS surface.
#[test]
fn channel_kind_does_not_drift_through_writes() {
    let mut profile = QuiltDeviceProfile::demo("quilt-kind");
    let kinds = |m: &DeviceManifest| -> Vec<(String, ChannelKind)> {
        m.readable
            .iter()
            .chain(m.writable.iter())
            .map(|c| (c.name.clone(), c.kind))
            .collect()
    };
    let before = kinds(&profile.build_manifest());
    // the demo sheet, by kind: three numbers, one bool, one text
    for (name, kind) in [
        ("bilge.depth", ChannelKind::Number),
        ("pump.duty", ChannelKind::Number),
        ("engine.throttle", ChannelKind::Number),
        ("engine.scram", ChannelKind::Bool),
        ("log.line", ChannelKind::Text),
    ] {
        assert!(
            before.contains(&(name.to_string(), kind)),
            "{name} should be {kind:?}: {before:?}"
        );
    }
    profile
        .write(&"quilt-kind".to_string(), "pump.duty", MhsValue::Int(42))
        .unwrap();
    assert_eq!(profile.sheet.get("pump.duty"), Some(&MhsValue::Int(42)));
    assert_eq!(kinds(&profile.build_manifest()), before);
}

// `{:?}` is the first thing a user reaches for. The profile prints a
// compact summary (never the cell values), the link prints only its name,
// and the pair summarises both sheets.
#[test]
fn debug_impls_are_compact() {
    let profile = QuiltDeviceProfile::demo("quilt-dbg");
    let s = format!("{profile:?}");
    assert!(s.starts_with("QuiltDeviceProfile {"), "{s}");
    for needle in [
        "device_id: \"quilt-dbg\"",
        "model: \"QuiltSheet 0.1\"",
        "cells: 5",
        "aborted: false",
        "grants: 0",
    ] {
        assert!(s.contains(needle), "{needle:?} missing from {s}");
    }
    assert!(
        !s.contains("bilge.depth"),
        "Debug must not dump cell values: {s}"
    );

    let link = FederationLink::to(Arc::new(Mutex::new(profile)));
    assert_eq!(format!("{link:?}"), "FederationLink { .. }");

    let pair = FederationPair::demo();
    let s = format!("{pair:?}");
    assert!(s.starts_with("FederationPair {"), "{s}");
    assert!(s.contains("device_id: \"quilt-A\""), "{s}");
    assert!(s.contains("device_id: \"quilt-B\""), "{s}");
    assert!(s.contains("a_clock: 0.0"), "{s}");
}
