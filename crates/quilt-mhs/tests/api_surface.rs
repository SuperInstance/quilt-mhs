//! The public API surface added in the "trustworthy core" round, pinned
//! from OUTSIDE the crate so these tests see exactly what a downstream
//! user sees — including the `#[non_exhaustive]` enums, which can only be
//! matched with a catch-all arm from here.
//!
//! Three surfaces:
//!
//! - [`DeviceManifest::validate`]: every shipped manifest passes, and each
//!   [`ManifestError`] variant is produced by a one-field mutation of a
//!   manifest that otherwise passes;
//! - [`MhsValue::from_json`] / [`MhsValue::to_json`]: natural JSON in,
//!   tagged wire form out, with the spelling of numbers preserved;
//! - [`MhsError`]: the no-retry classes, the `From` conversions a wire
//!   transport will `?` on, and `Eq`.

use quilt_mhs::controller::QuiltMhsAdapter;
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::mock::{
    mock_arm, mock_incubator, mock_laser, mock_microscope, mock_plate_handler, mock_thermal,
    MockMHS,
};
use quilt_mhs::mhs::types::{
    Channel, ChannelKind, DeviceManifest, ManifestError, MhsError, MhsResult, MhsValue,
};
use quilt_mhs::QuiltDeviceProfile;
use serde_json::json;

// -----------------------------------------------------------------------
// Manifest validation — what passes
// -----------------------------------------------------------------------

#[test]
fn every_mock_manifest_validates() {
    for (name, manifest) in [
        ("mock_arm", mock_arm()),
        ("mock_thermal", mock_thermal()),
        ("mock_incubator", mock_incubator()),
        ("mock_microscope", mock_microscope()),
        ("mock_plate_handler", mock_plate_handler()),
        ("mock_laser", mock_laser()),
    ] {
        assert_eq!(
            manifest.validate(),
            Ok(()),
            "{name} must validate, got {:?}",
            manifest.validate().err()
        );
    }
}

#[test]
fn the_demo_device_profile_manifest_validates() {
    let manifest = QuiltDeviceProfile::demo("x").build_manifest();
    assert_eq!(
        manifest.validate(),
        Ok(()),
        "demo profile must validate, got {:?}",
        manifest.validate().err()
    );
}

/// A read/write channel is listed in both `readable` and `writable` (the
/// plate handler's `plate.holder`, every IO cell of a device profile).
/// That is the normal shape, not a duplicate.
#[test]
fn a_channel_in_both_lists_is_not_a_duplicate() {
    let mut m = mock_thermal();
    let setpoint = m.writable[0].clone();
    m.readable.push(setpoint);
    assert_eq!(m.validate(), Ok(()));
}

/// Zero Hz means "unlimited" and is the documented way to say a channel
/// has no rate limit; a limit strictly inside a range is a tighter
/// enforced bound, not a disagreement.
#[test]
fn zero_rate_and_a_tighter_limit_are_accepted() {
    let mut m = mock_arm();
    m.safety.max_write_rate_hz.insert("gripper.cmd".into(), 0.0);
    m.safety
        .channel_limits
        .insert("joint1.target".into(), (-45.0, 45.0));
    assert_eq!(m.validate(), Ok(()));
}

// -----------------------------------------------------------------------
// Manifest validation — one rejection per ManifestError variant
// -----------------------------------------------------------------------

/// The writable channel named `name`, for mutating a known-good manifest.
fn writable_mut<'a>(manifest: &'a mut DeviceManifest, name: &str) -> &'a mut Channel {
    manifest
        .writable
        .iter_mut()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no writable channel {name}"))
}

#[test]
fn empty_device_id_is_rejected() {
    let mut m = mock_arm();
    m.device_id = String::new();
    assert_eq!(m.validate(), Err(ManifestError::EmptyDeviceId));
    // whitespace is as unaddressable as empty
    m.device_id = "   ".into();
    assert_eq!(m.validate(), Err(ManifestError::EmptyDeviceId));
}

#[test]
fn empty_transport_is_rejected() {
    let mut m = mock_arm();
    m.transport = String::new();
    assert_eq!(m.validate(), Err(ManifestError::EmptyTransport));
}

#[test]
fn a_channel_listed_twice_in_one_list_is_rejected() {
    let mut m = mock_arm();
    m.writable.push(m.writable[0].clone());
    assert_eq!(
        m.validate(),
        Err(ManifestError::DuplicateChannel("joint1.target".into()))
    );
    let mut m = mock_thermal();
    m.readable.push(m.readable[0].clone());
    assert_eq!(
        m.validate(),
        Err(ManifestError::DuplicateChannel("bath.temperature".into()))
    );
}

#[test]
fn an_inverted_or_non_finite_range_is_rejected() {
    let mut m = mock_thermal();
    writable_mut(&mut m, "pump.duty").range = Some((100.0, 0.0));
    assert_eq!(
        m.validate(),
        Err(ManifestError::BadRange {
            channel: "pump.duty".into(),
            range: (100.0, 0.0),
        })
    );

    let mut m = mock_thermal();
    writable_mut(&mut m, "pump.duty").range = Some((f64::NAN, 1.0));
    match m.validate() {
        Err(ManifestError::BadRange { channel, range }) => {
            assert_eq!(channel, "pump.duty");
            assert!(range.0.is_nan() && range.1 == 1.0, "{range:?}");
        }
        other => panic!("expected BadRange with a NaN bound, got {other:?}"),
    }

    let mut m = mock_thermal();
    writable_mut(&mut m, "pump.duty").range = Some((0.0, f64::INFINITY));
    assert!(matches!(
        m.validate(),
        Err(ManifestError::BadRange { channel, range })
            if channel == "pump.duty" && range.1 == f64::INFINITY
    ));
}

#[test]
fn an_inverted_or_non_finite_limit_is_rejected() {
    let mut m = mock_thermal();
    m.safety
        .channel_limits
        .insert("bath.setpoint".into(), (100.0, 0.0));
    assert_eq!(
        m.validate(),
        Err(ManifestError::BadLimit {
            channel: "bath.setpoint".into(),
            limit: (100.0, 0.0),
        })
    );
    m.safety
        .channel_limits
        .insert("bath.setpoint".into(), (f64::NAN, 100.0));
    assert!(matches!(
        m.validate(),
        Err(ManifestError::BadLimit { channel, limit }) if channel == "bath.setpoint" && limit.0.is_nan()
    ));
}

#[test]
fn a_negative_or_non_finite_rate_limit_is_rejected() {
    for hz in [-1.0, f64::NAN, f64::NEG_INFINITY, f64::INFINITY] {
        let mut m = mock_arm();
        m.safety
            .max_write_rate_hz
            .insert("joint1.target".into(), hz);
        match m.validate() {
            Err(ManifestError::BadRateLimit { channel, hz: got }) => {
                assert_eq!(channel, "joint1.target");
                assert!(got == hz || (got.is_nan() && hz.is_nan()), "{got} vs {hz}");
            }
            other => panic!("rate {hz}: expected BadRateLimit, got {other:?}"),
        }
    }
}

#[test]
fn a_limit_on_an_undeclared_channel_is_rejected() {
    let mut m = mock_arm();
    m.safety.channel_limits.insert("nope".into(), (0.0, 1.0));
    assert_eq!(
        m.validate(),
        Err(ManifestError::UnknownLimitChannel("nope".into()))
    );
    // A limit on a readable-only channel is accepted, not "unknown": it is
    // inert for writes and states the sensor's valid range. (The device
    // profile's `build_manifest` emits exactly this for its sensor cells.)
    let mut m = mock_arm();
    m.safety
        .channel_limits
        .insert("joint1.angle".into(), (-90.0, 90.0));
    assert_eq!(m.validate(), Ok(()));
}

#[test]
fn a_rate_limit_on_a_channel_that_is_not_writable_is_rejected() {
    let mut m = mock_arm();
    m.safety.max_write_rate_hz.insert("nope".into(), 1.0);
    assert_eq!(
        m.validate(),
        Err(ManifestError::UnknownRateLimitChannel("nope".into()))
    );
    // readable-only is "not writable" for a WRITE rate: meaningless, so refused
    let mut m = mock_arm();
    m.safety.max_write_rate_hz.insert("load.cell".into(), 1.0);
    assert_eq!(
        m.validate(),
        Err(ManifestError::UnknownRateLimitChannel("load.cell".into()))
    );
}

// A writable Bool or Text channel declares where an estop leaves it: the
// library will not guess a safe end (see UnparkableWritable).
fn bool_writable(name: &str) -> Channel {
    Channel {
        name: name.into(),
        writable: true,
        kind: ChannelKind::Bool,
        park: Some(MhsValue::Bool(false)),
        ..Default::default()
    }
}

fn text_writable(name: &str) -> Channel {
    Channel {
        name: name.into(),
        writable: true,
        kind: ChannelKind::Text,
        park: Some(MhsValue::Str(String::new())),
        ..Default::default()
    }
}

#[test]
fn a_range_on_a_bool_or_text_channel_is_rejected() {
    // a range declared on the channel itself
    let mut m = mock_thermal();
    let mut pump_on = bool_writable("pump.on");
    pump_on.range = Some((0.0, 1.0));
    m.writable.push(pump_on);
    assert_eq!(
        m.validate(),
        Err(ManifestError::UnrangedKind {
            channel: "pump.on".into(),
            kind: ChannelKind::Bool,
        })
    );
    // a limit in the envelope table
    let mut m = mock_thermal();
    m.writable.push(text_writable("log.note"));
    m.safety
        .channel_limits
        .insert("log.note".into(), (0.0, 1.0));
    assert_eq!(
        m.validate(),
        Err(ManifestError::UnrangedKind {
            channel: "log.note".into(),
            kind: ChannelKind::Text,
        })
    );
    // ... on a readable channel too: the declaration misleads either way
    let mut m = mock_thermal();
    let mut note = text_writable("note");
    note.writable = false;
    note.range = Some((0.0, 1.0));
    m.readable.push(note);
    assert_eq!(
        m.validate(),
        Err(ManifestError::UnrangedKind {
            channel: "note".into(),
            kind: ChannelKind::Text,
        })
    );
    // A limit on a readable channel is looked up too (it is accepted when
    // the channel is numeric), so a limit on a readable text channel is
    // still a kind error rather than silently inert.
    let mut m = mock_thermal();
    let mut note = text_writable("note");
    note.writable = false;
    m.readable.push(note);
    m.safety.channel_limits.insert("note".into(), (0.0, 1.0));
    assert_eq!(
        m.validate(),
        Err(ManifestError::UnrangedKind {
            channel: "note".into(),
            kind: ChannelKind::Text,
        })
    );
}

#[test]
fn a_writable_number_channel_with_no_bound_is_rejected() {
    let mut m = mock_thermal();
    writable_mut(&mut m, "pump.duty").range = None;
    m.safety.channel_limits.remove("pump.duty");
    assert_eq!(
        m.validate(),
        Err(ManifestError::UnenforcedWritable {
            channel: "pump.duty".into(),
        })
    );
}

/// Only writable channels with a NUMERIC axis must be bounded: a readable
/// channel has nothing to enforce, and bool/text writables have no numeric
/// axis — an enum index does, so an unbounded enum is refused.
#[test]
fn readable_and_non_numeric_channels_need_no_bound() {
    let mut m = mock_thermal();
    m.readable[0].range = None; // bath.temperature: readable, unbounded
    m.writable.push(bool_writable("pump.on"));
    m.writable.push(text_writable("log.note"));
    assert_eq!(m.validate(), Ok(()));
    // The enum index IS a numeric axis: the same channel unbounded fails,
    // and bounded it validates.
    m.writable.push(Channel {
        name: "mode".into(),
        writable: true,
        kind: ChannelKind::Enum,
        ..Default::default()
    });
    assert_eq!(
        m.validate(),
        Err(ManifestError::UnenforcedWritable {
            channel: "mode".into()
        })
    );
    let last = m.writable.last_mut().unwrap();
    last.range = Some((0.0, 3.0));
    assert_eq!(m.validate(), Ok(()));
}

#[test]
fn a_destructive_channel_without_a_grant_requirement_is_rejected() {
    let mut m = mock_arm();
    m.safety.destructive_requires_grant = false;
    assert_eq!(
        m.validate(),
        Err(ManifestError::DestructiveUnguarded {
            channel: "gripper.cmd".into(),
        })
    );
    // mock_laser is the control: no grants required AND no destructive channel
    assert_eq!(mock_laser().validate(), Ok(()));
}

#[test]
fn a_limit_outside_its_range_is_rejected() {
    // low side
    let mut m = mock_arm();
    m.safety
        .channel_limits
        .insert("joint1.target".into(), (-91.0, 90.0));
    assert_eq!(
        m.validate(),
        Err(ManifestError::LimitOutsideRange {
            channel: "joint1.target".into(),
        })
    );
    // high side
    let mut m = mock_arm();
    m.safety
        .channel_limits
        .insert("joint1.target".into(), (-90.0, 91.0));
    assert_eq!(
        m.validate(),
        Err(ManifestError::LimitOutsideRange {
            channel: "joint1.target".into(),
        })
    );
    // a limit equal to the range is inside it
    let mut m = mock_arm();
    m.safety
        .channel_limits
        .insert("joint1.target".into(), (-90.0, 90.0));
    assert_eq!(m.validate(), Ok(()));
}

// -----------------------------------------------------------------------
// ManifestError as a first-class error
// -----------------------------------------------------------------------

#[test]
fn manifest_error_is_display_error_and_serde() {
    let e = ManifestError::BadRange {
        channel: "joint1.target".into(),
        range: (1.0, 0.0),
    };
    // Display names the channel and the offending range
    let text = e.to_string();
    assert!(
        text.contains("joint1.target") && text.contains("(1.0, 0.0)"),
        "{text}"
    );
    // it is a std::error::Error
    let boxed: Box<dyn std::error::Error> = Box::new(e.clone());
    assert_eq!(boxed.to_string(), text);
    // and survives a JSON round trip (finite payloads)
    let json = serde_json::to_string(&e).unwrap();
    assert_eq!(
        json,
        r#"{"BadRange":{"channel":"joint1.target","range":[1.0,0.0]}}"#
    );
    assert_eq!(serde_json::from_str::<ManifestError>(&json).unwrap(), e);
}

#[test]
fn every_manifest_error_has_a_schema_and_a_message() {
    // The schema exists (an error report is something a tool can validate)
    let schema = serde_json::to_value(schemars::schema_for!(ManifestError)).unwrap();
    let variants = schema["oneOf"].as_array().expect("externally tagged enum");
    assert_eq!(variants.len(), 15, "one schema arm per rule");
    // Every variant renders something that names its subject
    let cases = [
        ManifestError::EmptyDeviceId,
        ManifestError::EmptyTransport,
        ManifestError::DuplicateChannel("c".into()),
        ManifestError::EmptyChannelName,
        ManifestError::ReadWriteMismatch {
            channel: "c".into(),
        },
        ManifestError::BadRange {
            channel: "c".into(),
            range: (1.0, 0.0),
        },
        ManifestError::BadLimit {
            channel: "c".into(),
            limit: (1.0, 0.0),
        },
        ManifestError::BadRateLimit {
            channel: "c".into(),
            hz: -1.0,
        },
        ManifestError::UnknownLimitChannel("c".into()),
        ManifestError::UnknownRateLimitChannel("c".into()),
        ManifestError::UnrangedKind {
            channel: "c".into(),
            kind: ChannelKind::Bool,
        },
        ManifestError::UnparkableWritable {
            channel: "c".into(),
            kind: ChannelKind::Bool,
        },
        ManifestError::UnenforcedWritable {
            channel: "c".into(),
        },
        ManifestError::DestructiveUnguarded {
            channel: "c".into(),
        },
        ManifestError::LimitOutsideRange {
            channel: "c".into(),
        },
    ];
    for e in &cases {
        let text = e.to_string();
        assert!(!text.is_empty(), "{e:?}");
        if !matches!(
            e,
            ManifestError::EmptyDeviceId | ManifestError::EmptyTransport
        ) {
            assert!(
                text.contains('c'),
                "{e:?} renders {text:?} without its channel"
            );
        }
    }
}

/// `#[non_exhaustive]`: the final arm is what a downstream crate must keep
/// for the rules a later release adds.
fn rule_class(e: &ManifestError) -> &'static str {
    match e {
        ManifestError::UnenforcedWritable { .. } => "unbounded",
        ManifestError::DestructiveUnguarded { .. } => "unguarded",
        _ => "other",
    }
}

#[test]
fn manifest_errors_match_with_a_catch_all() {
    assert_eq!(
        rule_class(&ManifestError::UnenforcedWritable {
            channel: "c".into()
        }),
        "unbounded"
    );
    assert_eq!(
        rule_class(&ManifestError::LimitOutsideRange {
            channel: "c".into()
        }),
        "other"
    );
}

// -----------------------------------------------------------------------
// MhsValue ↔ natural JSON
// -----------------------------------------------------------------------

#[test]
fn every_mhs_value_round_trips_through_natural_json() {
    let values = [
        MhsValue::Null,
        MhsValue::Bool(true),
        MhsValue::Bool(false),
        MhsValue::Int(0),
        MhsValue::Int(-7),
        MhsValue::Int(i64::MAX),
        MhsValue::Int(i64::MIN),
        MhsValue::Float(65.5),
        MhsValue::Float(-0.0),
        MhsValue::Float(1e300),
        MhsValue::Str(String::new()),
        MhsValue::Str("x".into()),
        MhsValue::Str("Ω".into()),
    ];
    for v in values {
        let as_json = v.to_json();
        assert_eq!(MhsValue::from_json(as_json.clone()), Ok(v.clone()), "{v:?}");
        assert_eq!(v.to_json(), as_json, "to_json must be deterministic");
    }
}

#[test]
fn from_json_maps_each_json_shape() {
    assert_eq!(MhsValue::from_json(json!(65)), Ok(MhsValue::Int(65)));
    assert_eq!(MhsValue::from_json(json!(65.5)), Ok(MhsValue::Float(65.5)));
    // the spelling is kept: `65.0` was written as a float
    assert_eq!(MhsValue::from_json(json!(65.0)), Ok(MhsValue::Float(65.0)));
    assert_eq!(
        MhsValue::from_json(json!("x")),
        Ok(MhsValue::Str("x".into()))
    );
    assert_eq!(MhsValue::from_json(json!(true)), Ok(MhsValue::Bool(true)));
    assert_eq!(MhsValue::from_json(json!(null)), Ok(MhsValue::Null));
    // an integer beyond i64 has no representation here at all: widening it
    // would be a different number, so it is refused, not converted
    match MhsValue::from_json(json!(u64::MAX)) {
        Err(MhsError::BadValue(msg)) => assert!(msg.contains(&u64::MAX.to_string()), "{msg}"),
        other => panic!("expected bad_value, got {other:?}"),
    }
}

#[test]
fn from_json_rejects_arrays_and_objects() {
    for container in [json!([1, 2]), json!([]), json!({ "a": 1 }), json!({})] {
        match MhsValue::from_json(container.clone()) {
            Err(MhsError::BadValue(msg)) => assert!(!msg.is_empty()),
            other => panic!("{container}: expected BadValue, got {other:?}"),
        }
    }
}

#[test]
fn to_json_is_the_inverse_of_from_json() {
    for j in [json!(65), json!(65.5), json!("x"), json!(true), json!(null)] {
        let v = MhsValue::from_json(j.clone()).unwrap();
        assert_eq!(v.to_json(), j);
    }
}

/// JSON cannot hold NaN or ±∞, so `to_json` (infallible by signature)
/// renders them as null. The envelope refuses such values before they
/// ever reach a device; this pins the one lossy corner.
#[test]
fn to_json_renders_non_finite_floats_as_null() {
    assert_eq!(MhsValue::Float(f64::NAN).to_json(), json!(null));
    assert_eq!(MhsValue::Float(f64::INFINITY).to_json(), json!(null));
    assert_eq!(MhsValue::Float(f64::NEG_INFINITY).to_json(), json!(null));
}

/// The natural-JSON helpers are a convenience beside the wire form; the
/// serde form stays externally tagged so the published schemas hold.
#[test]
fn the_serde_form_stays_externally_tagged() {
    assert_eq!(
        serde_json::to_value(MhsValue::Float(65.0)).unwrap(),
        json!({ "Float": 65.0 })
    );
    assert_eq!(
        serde_json::from_value::<MhsValue>(json!({ "Int": 3 })).unwrap(),
        MhsValue::Int(3)
    );
}

// -----------------------------------------------------------------------
// MhsError hygiene
// -----------------------------------------------------------------------

#[test]
fn is_safety_covers_the_three_no_retry_classes() {
    assert!(MhsError::SafetyViolation("d:c".into(), "outside".into()).is_safety());
    assert!(MhsError::GrantRequired("d:c".into()).is_safety());
    assert!(MhsError::Aborted("d:c".into()).is_safety());
}

#[test]
fn is_safety_excludes_caller_and_transport_faults() {
    assert!(!MhsError::Unknown("x".into()).is_safety());
    assert!(!MhsError::BadValue("x".into()).is_safety());
    assert!(!MhsError::NotMonotonic.is_safety());
    assert!(!MhsError::Transport("x".into()).is_safety());
}

/// The three no-retry errors, as a device actually returns them. The wrong-
/// channel write is checked before the abort on purpose: once latched, the
/// latch is the first thing the device reports.
#[test]
fn the_mock_returns_is_safety_errors_for_envelope_refusals() {
    let mut mhs = MockMHS::new();
    let arm = "mock-arm-01".to_string();
    // the envelope refused the value
    assert!(mhs
        .write(&arm, "joint1.target", MhsValue::Float(250.0))
        .unwrap_err()
        .is_safety());
    // the interlock refused the write
    assert!(mhs
        .write(&arm, "gripper.cmd", MhsValue::Float(1.0))
        .unwrap_err()
        .is_safety());
    // a wrong channel is a caller fault, not a safety refusal
    assert!(!mhs
        .write(&arm, "nope", MhsValue::Float(1.0))
        .unwrap_err()
        .is_safety());
    // the device is latched after an abort
    mhs.abort(&arm, "test").unwrap();
    assert!(mhs
        .write(&arm, "joint1.target", MhsValue::Float(1.0))
        .unwrap_err()
        .is_safety());
}

#[test]
fn error_conversions_keep_their_origin_in_the_message() {
    let json_err: MhsError = serde_json::from_str::<serde_json::Value>("{")
        .unwrap_err()
        .into();
    assert!(
        matches!(&json_err, MhsError::Transport(s) if s.starts_with("json: ")),
        "{json_err:?}"
    );
    let io_err: MhsError =
        std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pipe closed").into();
    assert!(
        matches!(&io_err, MhsError::Transport(s) if s.starts_with("io: ") && s.contains("pipe closed")),
        "{io_err:?}"
    );
}

/// The reason the `From` impls exist: a wire transport will `?` on both.
fn parse_frame(text: &str) -> MhsResult<serde_json::Value> {
    Ok(serde_json::from_str(text)?)
}

/// A reader that always fails, standing in for a dropped socket.
struct Broken;

impl std::io::Read for Broken {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "pipe closed",
        ))
    }
}

fn read_frame() -> MhsResult<String> {
    use std::io::Read;
    let mut s = String::new();
    Broken.read_to_string(&mut s)?;
    Ok(s)
}

#[test]
fn question_mark_converts_json_and_io_errors() {
    assert!(matches!(
        parse_frame("{"),
        Err(MhsError::Transport(s)) if s.starts_with("json: ")
    ));
    assert_eq!(parse_frame("1").unwrap(), json!(1));
    assert!(matches!(
        read_frame(),
        Err(MhsError::Transport(s)) if s.starts_with("io: ")
    ));
}

/// Forces the `Eq` bound at compile time; `assert_eq!` only needs
/// `PartialEq` and would not notice if `Eq` were dropped.
fn is_eq<T: Eq>(a: &T, b: &T) -> bool {
    a == b
}

#[test]
fn mhs_error_is_eq() {
    assert!(is_eq(&MhsError::NotMonotonic, &MhsError::NotMonotonic));
    assert!(is_eq(
        &MhsError::SafetyViolation("d".into(), "why".into()),
        &MhsError::SafetyViolation("d".into(), "why".into())
    ));
    assert!(!is_eq(
        &MhsError::Unknown("a".into()),
        &MhsError::Unknown("b".into())
    ));
}

/// `#[non_exhaustive]`: this match compiles only because of the final
/// binding arm — the arm a downstream crate must keep for the kinds a
/// later release adds.
fn classify(e: &MhsError) -> &'static str {
    match e {
        MhsError::Unknown(_) => "unknown",
        MhsError::SafetyViolation(..) | MhsError::GrantRequired(_) | MhsError::Aborted(_) => {
            "safety"
        }
        _ => "other",
    }
}

#[test]
fn non_exhaustive_errors_match_with_a_catch_all() {
    assert_eq!(classify(&MhsError::Unknown("x".into())), "unknown");
    assert_eq!(classify(&MhsError::Aborted("x".into())), "safety");
    assert_eq!(classify(&MhsError::Transport("x".into())), "other");
    assert_eq!(classify(&MhsError::NotMonotonic), "other");
}

// -----------------------------------------------------------------------
// controller: Debug without the transport
// -----------------------------------------------------------------------

#[test]
fn adapter_debug_reports_counts_not_the_transport() {
    let mut a = QuiltMhsAdapter::new(MockMHS::new());
    let out = format!("{a:?}");
    assert!(out.starts_with("QuiltMhsAdapter {"), "{out}");
    assert!(out.contains("bound_devices: 0"), "{out}");
    assert!(out.contains("cells: 0"), "{out}");
    assert!(out.contains("clock: 0.0"), "{out}");
    assert!(out.contains("grants: 0"), "{out}");

    a.bind("local", MhsValue::Int(1)).unwrap();
    a.bind_to_device("arm", &"mock-arm-01".to_string(), "joint1.target", &[])
        .unwrap();
    a.bind_to_device("bath", &"mock-thermal-01".to_string(), "bath.setpoint", &[])
        .unwrap();
    a.grant("arm", &"mock-arm-01".to_string(), "gripper.cmd")
        .unwrap();
    a.tick(1.5).unwrap();

    let out = format!("{a:?}");
    assert!(out.contains("bound_devices: 2"), "{out}");
    assert!(out.contains("cells: 3"), "{out}");
    assert!(out.contains("grants: 1"), "{out}");
    assert!(out.contains("clock: 1.5"), "{out}");
    // the transport, its devices and the cell values are not in the output
    assert!(!out.contains("mock-arm-01"), "{out}");
    assert!(!out.contains("MockMHS"), "{out}");
    assert!(!out.contains("joint1"), "{out}");
}
