//! The second adversarial pass (qtl: `~/fleet-handoff/reports/qmrl-second-adversarial.md`),
//! ported to assert what the crate now promises. The reviewer's repros asserted the defect
//! (`~/qmrl-review2/repros/crate/tests/adv2.rs`, `adv2b.rs`); all ten passed at tip `f794b52`,
//! which is the red half of these pins. `p1`/`p2`/`p3` are the two confirmed HIGHs and the enum
//! conversion MEDIUM; `p4` pins the integer boundary this crate cannot control (serde_json's
//! parse) so the doc claim stays honest; `p5` pins the FORGET link rollback; `p6` pins that the
//! conformance suite's teardown check (C9) now covers the whole writable set, not just the ranged
//! part of it — which is how A2 slipped past the first pass.
//!
//! The park cluster's rule, in one line: **a writable channel parks only where its own envelope
//! would let a command put it.** If no such value can be named, the manifest is refused.

use quilt_mhs::controller::QuiltMhsAdapter;
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::mock::MockMHS;
use quilt_mhs::mhs::sim::{Lab, SimDevice};
use quilt_mhs::mhs::types::*;
use std::collections::BTreeMap;

fn chan(name: &str, kind: ChannelKind, range: Option<(f64, f64)>) -> Channel {
    Channel {
        name: name.into(),
        unit: None,
        writable: true,
        range,
        destructive: false,
        kind,
        park: None,
    }
}

fn manifest(
    dev: &str,
    writable: Vec<Channel>,
    limits: BTreeMap<String, (f64, f64)>,
) -> DeviceManifest {
    DeviceManifest {
        device_id: dev.to_string(),
        model: "adv2".into(),
        firmware: "0".into(),
        tags: vec![],
        readable: vec![],
        writable,
        safety: SafetyEnvelope {
            channel_limits: limits,
            max_write_rate_hz: BTreeMap::new(),
            destructive_requires_grant: true,
            abort_supported: true,
        },
        transport: "test".into(),
    }
}

fn lab_with(manifest: DeviceManifest) -> Lab {
    let sim = SimDevice::new(manifest, BTreeMap::new()).expect("manifest validates");
    let mut lab = Lab::default();
    lab.add_device(sim).unwrap();
    lab
}

fn s(dev: &str) -> DeviceId {
    dev.to_string()
}

/// P1 / A2 (HIGH): a writable bounded ONLY by `channel_limits` is a real
/// envelope, so an estop parks it at that envelope's floor. It is never
/// left live at its last commanded value.
#[test]
fn p1_a_limit_only_writable_parks_at_its_envelope_floor() {
    let mut limits = BTreeMap::new();
    limits.insert("laser.power".to_string(), (0.0, 100.0));
    let m = manifest(
        "laser",
        vec![chan("laser.power", ChannelKind::Number, None)],
        limits.clone(),
    );
    m.validate().expect("a limit-only writable is valid");
    // The manifest names where the estop leaves it, from the limit.
    assert_eq!(
        m.park_of(&m.writable[0]),
        Some(MhsValue::Float(0.0)),
        "zero is inside the enforced limit, so that is the floor"
    );
    let mut lab = lab_with(m);
    lab.write(&s("laser"), "laser.power", MhsValue::Float(100.0))
        .unwrap();
    lab.abort(&s("laser"), "estop").unwrap();
    assert_eq!(
        lab.read(&s("laser"), "laser.power").unwrap().value,
        MhsValue::Float(0.0),
        "A2: estop left a limit-only channel live"
    );

    // A limit that does not contain zero parks at the limit floor.
    let mut limits = BTreeMap::new();
    limits.insert("pump.duty".to_string(), (10.0, 50.0));
    let m = manifest(
        "pump",
        vec![chan("pump.duty", ChannelKind::Number, None)],
        limits,
    );
    m.validate().expect("valid");
    let mut lab = lab_with(m);
    lab.write(&s("pump"), "pump.duty", MhsValue::Float(50.0))
        .unwrap();
    lab.abort(&s("pump"), "estop").unwrap();
    assert_eq!(
        lab.read(&s("pump"), "pump.duty").unwrap().value,
        MhsValue::Float(10.0),
        "the limit floor is the safe end when zero is unreachable"
    );
}

/// P2 / A1 (HIGH): a declared park is checked against the channel's own
/// envelope, not just its shape. An out-of-range park is a manifest error
/// at load time, and the estop path can never store a value a command
/// write would be refused.
#[test]
fn p2_a_declared_park_must_sit_inside_the_channels_own_envelope() {
    let mut ch = chan("stage.x", ChannelKind::Number, Some((0.0, 10.0)));
    ch.park = Some(MhsValue::Float(9999.0));
    let m = manifest("stage", vec![ch], BTreeMap::new());
    assert_eq!(
        m.validate(),
        Err(ManifestError::UnparkableWritable {
            channel: "stage.x".into(),
            kind: ChannelKind::Number,
        }),
        "A1: a park outside the range validated"
    );
    // It is refused before any device exists, and the helper that would
    // have handed it to the estop returns nothing at all.
    assert!(matches!(
        SimDevice::new(m.clone(), BTreeMap::new()),
        Err(MhsError::Transport(_))
    ));
    assert_eq!(m.writable[0].park_as_value(), None);
    assert_eq!(m.park_of(&m.writable[0]), None);

    // A park outside the ENFORCED LIMIT is the same hazard.
    let mut ch = chan("stage.y", ChannelKind::Number, Some((0.0, 10.0)));
    ch.park = Some(MhsValue::Float(-3.0));
    let mut limits = BTreeMap::new();
    limits.insert("stage.y".to_string(), (0.0, 5.0));
    let m = manifest("stage", vec![ch], limits);
    assert_eq!(
        m.validate(),
        Err(ManifestError::UnparkableWritable {
            channel: "stage.y".into(),
            kind: ChannelKind::Number,
        })
    );

    // Control: a park inside the envelope is honored exactly, and lands.
    let mut ch = chan("stage.z", ChannelKind::Number, Some((0.0, 10.0)));
    ch.park = Some(MhsValue::Float(4.0));
    let m = manifest("stage", vec![ch], BTreeMap::new());
    m.validate().expect("an in-envelope park is valid");
    let mut lab = lab_with(m);
    lab.write(&s("stage"), "stage.z", MhsValue::Float(9.0))
        .unwrap();
    lab.abort(&s("stage"), "estop").unwrap();
    assert_eq!(
        lab.read(&s("stage"), "stage.z").unwrap().value,
        MhsValue::Float(4.0),
        "the declared park is where the estop leaves it"
    );
}

/// P3 / A4 (MEDIUM): an enum parks at an honest index. A fractional floor,
/// or a floor no `i64` index can carry, is refused at validation instead of
/// truncated or saturated into the state.
#[test]
fn p3_an_enum_parks_at_an_honest_index_or_the_manifest_is_refused() {
    // Fractional floor: Int(0) is outside [0.5, 3.5], Int(1) would be a
    // value the vendor never named. There is no honest park: refuse.
    let fractional = manifest(
        "valve",
        vec![chan("valve.pos", ChannelKind::Enum, Some((0.5, 3.5)))],
        BTreeMap::new(),
    );
    assert_eq!(
        fractional.validate(),
        Err(ManifestError::UnparkableWritable {
            channel: "valve.pos".into(),
            kind: ChannelKind::Enum,
        }),
        "A4: a fractional enum floor validated"
    );

    // A floor beyond i64: saturating to i64::MAX parks the channel outside
    // its own range. Refused too.
    let huge = manifest(
        "far",
        vec![chan("far.pos", ChannelKind::Enum, Some((1.0e19, 2.0e19)))],
        BTreeMap::new(),
    );
    assert_eq!(
        huge.validate(),
        Err(ManifestError::UnparkableWritable {
            channel: "far.pos".into(),
            kind: ChannelKind::Enum,
        }),
        "A4: a saturating enum floor validated"
    );
    assert_eq!(huge.writable[0].park_as_value(), None);

    // Control: an integral enum parks at the index, in range.
    let ok = manifest(
        "mode",
        vec![chan("mode.sel", ChannelKind::Enum, Some((1.0, 3.0)))],
        BTreeMap::new(),
    );
    ok.validate().expect("an integral enum validates");
    let park = ok.park_of(&ok.writable[0]).expect("parks");
    assert_eq!(park, MhsValue::Int(1));
    assert_eq!(
        ok.writable[0].range_contains(&park),
        Some(true),
        "the parked index sits inside its own range"
    );
    let mut lab = lab_with(ok);
    lab.write(&s("mode"), "mode.sel", MhsValue::Int(3)).unwrap();
    lab.abort(&s("mode"), "estop").unwrap();
    assert_eq!(
        lab.read(&s("mode"), "mode.sel").unwrap().value,
        MhsValue::Int(1)
    );
}

/// Every value an estop stores is one a command could have written. Swept
/// across the shapes the park rule can produce: range, limit, declared.
#[test]
fn p4_no_parked_value_is_one_the_channel_would_refuse() {
    let mut cases: Vec<DeviceManifest> = vec![];
    let mut limits = BTreeMap::new();
    limits.insert("a.pow".to_string(), (0.0, 100.0));
    cases.push(manifest(
        "d",
        vec![chan("a.pow", ChannelKind::Number, None)],
        limits,
    ));
    cases.push(manifest(
        "d",
        vec![chan("b.pow", ChannelKind::Number, Some((-5.0, 5.0)))],
        BTreeMap::new(),
    ));
    cases.push(manifest(
        "d",
        vec![chan("c.mode", ChannelKind::Enum, Some((2.0, 7.0)))],
        BTreeMap::new(),
    ));
    let mut declared = chan("d.flag", ChannelKind::Bool, None);
    declared.park = Some(MhsValue::Bool(true));
    cases.push(manifest("d", vec![declared], BTreeMap::new()));
    let mut text = chan("e.note", ChannelKind::Text, None);
    text.park = Some(MhsValue::Str("halt".into()));
    cases.push(manifest("d", vec![text], BTreeMap::new()));

    for m in cases {
        m.validate().expect("these manifests are valid");
        for ch in &m.writable {
            let park = m
                .park_of(ch)
                .unwrap_or_else(|| panic!("{} parks nowhere", ch.name));
            assert!(
                ch.kind.accepts(&park),
                "{}: {park:?} rejects its park",
                ch.name
            );
            if let Some(b) = ch.range {
                assert!(
                    interval_contains(&park, b.0, b.1),
                    "{}: park {park:?} outside declared range {b:?}",
                    ch.name
                );
            }
            if let Some(l) = m.safety.channel_limits.get(&ch.name) {
                assert!(
                    interval_contains(&park, l.0, l.1),
                    "{}: park {park:?} outside enforced limit {l:?}",
                    ch.name
                );
            }
        }
    }
}

/// A3 boundary pin: what `from_json` can and cannot promise. An integer
/// spelled inside `i64` is exact; one in `(i64::MAX, u64::MAX]` is refused
/// by name; one past serde_json's own integer types reaches this crate
/// ALREADY widened to a float, and the docs say so rather than claiming
/// exactness this layer cannot keep.
#[test]
fn p3b_the_integer_boundary_is_what_the_docs_say_it_is() {
    let exact = ["9223372036854775807", "-9223372036854775808", "65"];
    for c in exact {
        let j: serde_json::Value = serde_json::from_str(c).unwrap();
        assert!(
            matches!(MhsValue::from_json(j), Ok(MhsValue::Int(_))),
            "{c} lost its integer-ness"
        );
    }
    // Refused by name: still an integer serde_json can name.
    for c in ["9223372036854775808", "18446744073709551615"] {
        let j: serde_json::Value = serde_json::from_str(c).unwrap();
        match MhsValue::from_json(j) {
            Err(MhsError::BadValue(msg)) => assert!(msg.contains(c), "{msg}"),
            other => panic!("{c}: expected bad_value, got {other:?}"),
        }
    }
    // Past serde_json's integer types the spelling is gone before this
    // crate sees it: these arrive as floats, as the from_json docs state.
    for c in [
        "18446744073709551616",
        "-9223372036854775809",
        "100000000000000000000",
    ] {
        let j: serde_json::Value = serde_json::from_str(c).unwrap();
        assert!(
            matches!(MhsValue::from_json(j), Ok(MhsValue::Float(_))),
            "{c}: expected the documented float read"
        );
    }
}

/// A8 (LOW, fixed): a FORGET that fails at the transport leaves the cell
/// exactly as it was — links intact, nothing half-torn-down — so the retry
/// is the same operation, not a different one with a different receipt.
#[test]
fn p5_a_failed_forget_leaves_the_cell_whole_and_the_retry_is_the_same_call() {
    struct Flaky {
        lab: MockMHS,
        die_next_abort: bool,
    }
    impl MhsClient for Flaky {
        fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
            self.lab.discover()
        }
        fn manifest(&mut self, d: &DeviceId) -> MhsResult<DeviceManifest> {
            self.lab.manifest(d)
        }
        fn read(&mut self, d: &DeviceId, c: &str) -> MhsResult<Sample> {
            self.lab.read(d, c)
        }
        fn write(&mut self, d: &DeviceId, c: &str, v: MhsValue) -> MhsResult<Sample> {
            self.lab.write(d, c, v)
        }
        fn run_program(&mut self, s: Vec<Command>) -> MhsResult<ProgramReceipt> {
            self.lab.run_program(s)
        }
        fn abort(&mut self, d: &DeviceId, r: &str) -> MhsResult<AbortReceipt> {
            if self.die_next_abort {
                self.die_next_abort = false;
                return Err(MhsError::Transport("died mid-abort".into()));
            }
            self.lab.abort(d, r)
        }
        fn hold_grant(&mut self, d: &DeviceId, c: &str) -> MhsResult<()> {
            self.lab.hold_grant(d, c)
        }
        fn release_grant(&mut self, d: &DeviceId, c: &str) -> MhsResult<()> {
            self.lab.release_grant(d, c)
        }
    }
    let dev = s("mock-arm-01");
    let mut a = QuiltMhsAdapter::new(Flaky {
        lab: MockMHS::new(),
        die_next_abort: true,
    });
    a.bind_to_device("grip", &dev, "gripper.cmd", &[]).unwrap();
    a.bind_to_device("watch", &dev, "joint1.angle", &[])
        .unwrap();
    a.link("watch", "grip").unwrap();
    a.link("grip", "watch").unwrap();
    a.grant("grip", &dev, "gripper.cmd").unwrap();

    let e = a.forget("grip").unwrap_err();
    assert!(e.to_string().contains("died mid-abort"), "{e}");

    // The cell survived the failure whole: still linked in both directions.
    assert!(
        a.link_closure("grip").contains("watch"),
        "A8: the outbound link was destroyed by a FORGET that failed"
    );
    assert!(
        a.link_closure("watch").contains("grip"),
        "A8: the inbound link was destroyed by a FORGET that failed"
    );
    assert!(a.faults().contains_key(&dev), "the fault is still recorded");

    // The retry is the same call, and reports the whole teardown.
    let receipt = a.forget("grip").expect("the retry completes");
    assert_eq!(receipt.links_removed, 2, "both links go in the retry");
    assert!(
        receipt.devices_aborted.contains(&dev),
        "the device is stopped"
    );
    assert!(
        a.faults().is_empty(),
        "the fault clears with the confirmed stop"
    );
}

use quilt_mhs::mhs::conformance::run_conformance;

/// A transport that tears down only what has a `range` — the A2 shape. It
/// delegates everything to a real [`Lab`], then puts the limit-only channel
/// back at the value the last command left it at, exactly as a partial
/// teardown would leave it.
struct HalfTeardown {
    inner: Lab,
}

impl MhsClient for HalfTeardown {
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
        let receipt = self.inner.abort(device, reason)?;
        // The teardown forgot the channel that has a limit and no range: it
        // is still sitting at the value the last command left it at.
        self.inner
            .disturb(device, "laser.power", MhsValue::Float(88.0))?;
        Ok(receipt)
    }
}

/// P6 / A2 coverage: C9 must fail a transport that parks the ranged
/// channels and leaves a limit-only writable live. Before round 2 C9
/// filtered on `c.range.is_some()`, so this transport passed the suite.
#[test]
fn p6_conformance_c9_probes_the_whole_writable_set() {
    let mut limits = BTreeMap::new();
    limits.insert("laser.power".to_string(), (0.0, 100.0));
    let m = manifest(
        "teardown-01",
        vec![
            chan("bath.setpoint", ChannelKind::Number, Some((5.0, 50.0))),
            chan("laser.power", ChannelKind::Number, None),
        ],
        limits,
    );
    // A one-device lab: the suite must probe THIS transport's teardown,
    // not one of the mock lab's six.
    // The channel the teardown will forget is LIVE at a commanded value,
    // not sitting at its park floor already.
    let mut live = BTreeMap::new();
    live.insert("laser.power".to_string(), MhsValue::Float(88.0));
    let mut lab = Lab::empty();
    lab.add_device(SimDevice::new(m, live).expect("valid"))
        .expect("added");

    let results = run_conformance(&mut HalfTeardown { inner: lab });
    let c9 = results
        .iter()
        .find(|r| r.id == "C9")
        .expect("C9 is in the report");
    assert!(
        !c9.skipped,
        "C9 must run against this transport, not skip it: {}",
        c9.detail
    );
    assert!(
        !c9.passed && c9.detail.contains("not parked") && c9.detail.contains("laser.power"),
        "C9 must fail the teardown by naming the limit-only channel it left live: {}",
        c9.detail
    );
}
