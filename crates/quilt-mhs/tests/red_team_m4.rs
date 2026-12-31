//! The adversarial round's pins: every test here is an executable repro
//! from the external M4 review (findings F3, F4, F5, F7, F10, F12, F20),
//! ported from `~/qmrl-review/repros/crate/crates/quilt-mhs/tests/repro_m4triage.rs`
//! and turned to assert the behaviour the crate now promises. The repros
//! asserted the defect; these assert the fix, so a regression of any of
//! them fails here first.
//!
//! `r1`..`r7` keep the repro numbers so a finding can be traced from the
//! review report to its pin.

use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::mock::MockMHS;
use quilt_mhs::mhs::sim::{Lab, SimDevice};
use quilt_mhs::mhs::types::*;
use quilt_mhs::mhs::wire::WireServer;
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

/// The same channel with the safe end the vendor declares — the only
/// honest way to park a boolean or a text channel.
fn parked(mut ch: Channel, park: MhsValue) -> Channel {
    ch.park = Some(park);
    ch
}

fn lab_with(dev: &str, chans: Vec<Channel>) -> Lab {
    let manifest = bench(dev, chans);
    let sim = SimDevice::new(manifest, BTreeMap::new()).expect("manifest validates");
    let mut lab = Lab::default();
    lab.add_device(sim).unwrap();
    lab
}

fn bench(dev: &str, chans: Vec<Channel>) -> DeviceManifest {
    DeviceManifest {
        device_id: dev.to_string(),
        model: "repro".into(),
        firmware: "0".into(),
        tags: vec![],
        readable: vec![],
        writable: chans,
        safety: SafetyEnvelope {
            channel_limits: BTreeMap::new(),
            max_write_rate_hz: BTreeMap::new(),
            destructive_requires_grant: true,
            abort_supported: true,
        },
        transport: "test".into(),
    }
}

fn s(dev: &str) -> DeviceId {
    dev.to_string()
}

/// R1 / F4: an Enum writable is a bounded axis — an unbounded one is not a
/// manifest, and a bounded one refuses an index outside its range.
#[test]
fn r1_an_enum_writable_must_be_bounded_and_is_bounded() {
    let unbounded = bench("stage", vec![chan("stage.mode", ChannelKind::Enum, None)]);
    assert_eq!(
        unbounded.validate(),
        Err(ManifestError::UnenforcedWritable {
            channel: "stage.mode".into()
        })
    );
    // The same device cannot be built at all.
    let e = SimDevice::new(unbounded, BTreeMap::new()).unwrap_err();
    assert!(matches!(e, MhsError::Transport(_)), "{e:?}");

    let mut lab = lab_with(
        "stage",
        vec![chan("stage.mode", ChannelKind::Enum, Some((0.0, 2.0)))],
    );
    let big = MhsValue::Int(i64::MAX);
    let e = lab.write(&s("stage"), "stage.mode", big).unwrap_err();
    assert!(matches!(e, MhsError::SafetyViolation(_, _)), "{e:?}");
    lab.write(&s("stage"), "stage.mode", MhsValue::Int(2))
        .expect("an in-range index writes");
    assert_eq!(
        lab.read(&s("stage"), "stage.mode").unwrap().value,
        MhsValue::Int(2)
    );
}

/// R2 / F3: an estop parks every writable channel, not only the ranged
/// ones — a boolean enable does not survive the stop live.
#[test]
fn r2_an_abort_parks_a_bool_enable_and_a_text_channel() {
    // An enable parks off. The other polarity is legal too and is the
    // vendor's to declare — see r2b below for the scram, which parks ON.
    let mut lab = lab_with(
        "laser",
        vec![
            parked(
                chan("laser.enabled", ChannelKind::Bool, None),
                MhsValue::Bool(false),
            ),
            parked(
                chan("laser.note", ChannelKind::Text, None),
                MhsValue::Str(String::new()),
            ),
            chan("laser.power", ChannelKind::Number, Some((0.0, 100.0))),
        ],
    );
    lab.write(&s("laser"), "laser.enabled", MhsValue::Bool(true))
        .unwrap();
    lab.write(&s("laser"), "laser.note", MhsValue::Str("firing".into()))
        .unwrap();
    lab.write(&s("laser"), "laser.power", MhsValue::Float(80.0))
        .unwrap();
    lab.abort(&s("laser"), "estop").unwrap();
    assert_eq!(
        lab.read(&s("laser"), "laser.power").unwrap().value,
        MhsValue::Float(0.0),
        "ranged channel parks as claimed"
    );
    assert_eq!(
        lab.read(&s("laser"), "laser.enabled").unwrap().value,
        MhsValue::Bool(false),
        "F3: the enable survived the estop"
    );
    assert_eq!(
        lab.read(&s("laser"), "laser.note").unwrap().value,
        MhsValue::Str(String::new()),
        "F3: the text channel survived the estop"
    );
}

/// R2b / F3: the park value is declared, never guessed, because the safe
/// end of a boolean is a fact about the machine. A scram parks ENGAGED:
/// an estop that parked it `false` would un-trip the safety it is there
/// to assert. And a writable boolean that declares nothing is not a
/// manifest at all.
#[test]
fn r2b_an_estop_parks_a_scram_engaged_and_refuses_an_undeclared_boolean() {
    let mut lab = lab_with(
        "tug",
        vec![parked(
            chan("engine.scram", ChannelKind::Bool, None),
            MhsValue::Bool(true),
        )],
    );
    lab.write(&s("tug"), "engine.scram", MhsValue::Bool(true))
        .unwrap();
    lab.abort(&s("tug"), "estop").unwrap();
    assert_eq!(
        lab.read(&s("tug"), "engine.scram").unwrap().value,
        MhsValue::Bool(true),
        "the declared safe end is where an estop leaves it"
    );

    // The undeclared one is refused as a manifest, not served unfloored.
    let undeclared = bench("tug", vec![chan("engine.scram", ChannelKind::Bool, None)]);
    assert_eq!(
        undeclared.validate(),
        Err(ManifestError::UnparkableWritable {
            channel: "engine.scram".into(),
            kind: ChannelKind::Bool,
        })
    );
    // A park value the channel would not accept is the same hazard.
    let wrong = parked(
        chan("engine.scram", ChannelKind::Bool, None),
        MhsValue::Str("safe".into()),
    );
    assert_eq!(
        bench("tug", vec![wrong]).validate(),
        Err(ManifestError::UnparkableWritable {
            channel: "engine.scram".into(),
            kind: ChannelKind::Bool,
        })
    );
}

/// R3 / F10: an integer the envelope cannot hold exactly is refused, not
/// silently widened into a float that is not the number that was sent.
#[test]
fn r3_an_integer_beyond_i64_is_refused_not_demoted() {
    let v = serde_json::from_str::<serde_json::Value>("18446744073709551615").unwrap();
    let e = MhsValue::from_json(v).unwrap_err();
    match e {
        MhsError::BadValue(msg) => assert!(
            msg.contains("18446744073709551615"),
            "the refusal names the number: {msg}"
        ),
        other => panic!("expected bad_value, got {other:?}"),
    }
    // Everything that does fit keeps its spelling exactly, as before.
    assert_eq!(
        MhsValue::from_json(serde_json::json!(i64::MAX)),
        Ok(MhsValue::Int(i64::MAX))
    );
    assert_eq!(
        MhsValue::from_json(serde_json::json!(65)),
        Ok(MhsValue::Int(65))
    );
    assert_eq!(
        MhsValue::from_json(serde_json::json!(65.0)),
        Ok(MhsValue::Float(65.0))
    );
}

/// R4 / F7: a line whose `id` is null or absent is a notification, and a
/// notification is never answered — whatever else is wrong with it. A line
/// that cannot be read at all is a framing error and is still answered.
#[test]
fn r4_a_notification_is_never_answered_however_malformed_it_is() {
    let mut server = WireServer::new(MockMHS::new());
    for line in [
        r#"{"id":null,"method":"write","params":"oops"}"#,
        r#"{"method":"write","params":7}"#,
        r#"{"id":null,"method":"write","extra":1}"#,
        r#"{"method":"write"}"#,
        r#"{"id":null,"method":123}"#,
        r#"{"id":null,"params":{}}"#,
    ] {
        assert_eq!(server.handle_line(line), None, "F7: answered {line}");
    }
    // Control — a valid notification is silent too.
    assert_eq!(
        server.handle_line(r#"{"id":null,"method":"discover"}"#),
        None
    );
    // Control — the framing carve-out still answers: the server could not
    // read an id, so it says so once with a null id.
    let refused = server
        .handle_line("not json at all")
        .expect("a framing error is answered");
    assert!(
        refused.contains(r#"{"id":null}"#) || refused.starts_with(r#"{"id":null"#),
        "{refused}"
    );
    // Control — a real request still gets its answer, and the next request
    // after the silent notifications is answered with its own id: the
    // stream never desynced.
    let answered = server
        .handle_line(r#"{"id":7,"method":"discover","params":{}}"#)
        .expect("a request is answered");
    assert!(answered.starts_with(r#"{"id":7,"ok":true"#), "{answered}");
}

/// R5 / F20: the park helper hands back a value the channel itself
/// accepts — an `Int` index for an enum, never a float no command could
/// write there.
#[test]
fn r5_park_as_value_is_a_value_the_channel_accepts() {
    let ranged_enum = chan("stage.pos", ChannelKind::Enum, Some((0.0, 10.0)));
    assert_eq!(ranged_enum.park_as_value(), Some(MhsValue::Int(0)));
    let anchored = chan("stage.pos", ChannelKind::Enum, Some((1.0, 3.0)));
    assert_eq!(anchored.park_as_value(), Some(MhsValue::Int(1)));
    let number = chan("bath.setpoint", ChannelKind::Number, Some((0.0, 100.0)));
    assert_eq!(number.park_as_value(), Some(MhsValue::Float(0.0)));
    // A declared park wins, in the channel's own kind.
    let boolean = parked(
        chan("laser.enabled", ChannelKind::Bool, None),
        MhsValue::Bool(false),
    );
    assert_eq!(boolean.park_as_value(), Some(MhsValue::Bool(false)));
    let text = parked(
        chan("log.note", ChannelKind::Text, None),
        MhsValue::Str(String::new()),
    );
    assert_eq!(text.park_as_value(), Some(MhsValue::Str(String::new())));
    // Every value the helper returns is one its channel accepts: parking
    // never puts a channel in a state no command could write.
    for ch in [ranged_enum, anchored, number, boolean, text] {
        if let Some(v) = ch.park_as_value() {
            assert!(ch.kind.accepts(&v), "{:?} parks {v:?}", ch.name);
        }
    }
}

/// R7 / F5: FORGET fails CLOSED. When the transport dies between the grant
/// release and the abort, the machine is NOT left running with the
/// controller still reporting a grant it no longer has: the device is
/// recorded as unknown-state, the grant record goes with the release that
/// really happened, and every path that could drive the device refuses it
/// until the fault is reconciled.
#[test]
fn r7_forget_fails_closed_when_the_transport_dies_mid_teardown() {
    use quilt_mhs::controller::QuiltMhsAdapter;

    struct DyingAbort {
        lab: MockMHS,
        abort_dies: bool,
    }
    impl MhsClient for DyingAbort {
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
            if self.abort_dies {
                return Err(MhsError::Transport("the wire child died mid-abort".into()));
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

    let mut a = QuiltMhsAdapter::new(DyingAbort {
        lab: MockMHS::new(),
        abort_dies: true,
    });
    let dev = s("mock-arm-01");
    a.bind_to_device("grip", &dev, "gripper.cmd", &[]).unwrap();
    a.grant("grip", &dev, "gripper.cmd").unwrap();

    // FORGET reports the failure and never a completed stop.
    let e = a.forget("grip").unwrap_err();
    assert!(e.to_string().contains("died mid-abort"), "{e}");

    // Fail-open, part 1: the device is recorded as unknown-state.
    assert!(
        a.faults().contains_key(&dev),
        "F5: nothing records that the stop failed: {:?}",
        a.faults()
    );
    // Fail-open, part 2: the controller no longer claims the grant the
    // transport already took back.
    assert!(
        !a.interlocks()
            .contains_key(&(dev.clone(), "gripper.cmd".to_string())),
        "F5: interlocks() still reports a released grant: {:?}",
        a.interlocks()
    );
    // Fail-open, part 3: nothing can drive the machine again. Reads still
    // work — an operator has to see the machine to judge it.
    a.bind_to_device("other", &dev, "joint1.target", &[])
        .expect("a suspect device can still be read");
    let e = a.effect("other", MhsValue::Float(45.0)).unwrap_err();
    assert!(
        matches!(e, MhsError::Aborted(_)),
        "F5: a write to the un-parked device was accepted: {e:?}"
    );
    let e = a.grant("other", &dev, "joint1.target").unwrap_err();
    assert!(matches!(e, MhsError::Aborted(_)), "{e:?}");
    a.view("other").expect("reads still work");

    // The teardown stays pending, and reconcile clears the fault by
    // actually stopping the device.
    a.client_mut().abort_dies = false;
    let receipt = a.reconcile(&dev).expect("the retry stops the device");
    assert!(receipt.latched, "the retry latched the device");
    assert!(a.faults().is_empty(), "the fault cleared with the stop");
    // And the write is now refused for the ordinary reason: the device is
    // genuinely latched, which is where a machine in doubt belongs.
    let e = a.effect("other", MhsValue::Float(45.0)).unwrap_err();
    assert!(matches!(e, MhsError::Aborted(_)), "{e:?}");
}

/// R6 / F12 (the refutation): the lab clock is not bricked by absurd
/// polls — sub-ulp `dt` is absorbed and a large poll still advances it.
#[test]
fn r6_a_huge_clock_absorbs_a_small_dt_but_is_not_bricked() {
    let mut lab = MockMHS::new();
    let mut t = lab.poll(1e307).unwrap();
    t = lab.poll(1e307).unwrap_or(t);
    t = lab.poll(1e307).unwrap_or(t);
    assert!(t.is_finite());
    let t2 = lab.poll(1.0).unwrap();
    assert_eq!(t, t2, "sub-ulp dt absorbed (limiter stalls)");
    let t3 = lab.poll(1e307).unwrap();
    assert!(t3 > t2, "a large poll still advances the clock");
}
