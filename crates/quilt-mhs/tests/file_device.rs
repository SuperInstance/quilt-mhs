//! Devices defined in JSON (`mhs::file`), pinned from outside the crate.
//! This is how a device vendor ports an instrument without writing Rust
//! (A-1, A-14), so the bar is: the crate's own example files ARE the mock
//! bath and laser, a lab loaded from them passes the same conformance
//! suite the mock passes and behaves the same under the same commands —
//! and every way a file can be wrong is refused with an error that names
//! the field, the channel or the file at fault, before anything is served.

use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::conformance::{all_pass, report, run_conformance};
use quilt_mhs::mhs::file::{load_device, load_lab, parse_device, DeviceSpec, LagSpec};
use quilt_mhs::mhs::mock::{
    mock_laser, mock_laser_state, mock_thermal, mock_thermal_state, JournalEntry, MockMHS,
};
use quilt_mhs::mhs::sim::{Lab, SimDevice};
use quilt_mhs::mhs::types::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/devices")
}

fn bath_path() -> PathBuf {
    examples_dir().join("thermal-bath.json")
}

fn laser_path() -> PathBuf {
    examples_dir().join("laser.json")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn f(x: f64) -> MhsValue {
    MhsValue::Float(x)
}

fn num(lab: &mut Lab, device: &str, channel: &str) -> f64 {
    lab.read(&device.to_string(), channel)
        .unwrap()
        .value
        .as_f64()
        .unwrap()
}

// ── 1. The example files are the mock devices ──────────────────────────

#[test]
fn the_example_files_parse_into_the_mock_bath_and_laser() {
    let bath = parse_device(&read(&bath_path())).unwrap();
    assert_eq!(bath.manifest().validate(), Ok(()));
    assert_eq!(
        bath.manifest(),
        &mock_thermal(),
        "thermal-bath.json must be the mock bath, faithfully"
    );
    for (channel, value) in mock_thermal_state() {
        assert_eq!(bath.value(&channel), Some(&value), "{channel}");
    }

    let laser = parse_device(&read(&laser_path())).unwrap();
    assert_eq!(laser.manifest().validate(), Ok(()));
    assert_eq!(
        laser.manifest(),
        &mock_laser(),
        "laser.json must be the mock laser, faithfully"
    );
    for (channel, value) in mock_laser_state() {
        assert_eq!(laser.value(&channel), Some(&value), "{channel}");
    }
}

#[test]
fn load_device_reads_the_same_device_from_disk() {
    let from_disk = load_device(&bath_path()).unwrap();
    let from_text = parse_device(&read(&bath_path())).unwrap();
    assert_eq!(from_disk.manifest(), from_text.manifest());
    assert_eq!(from_disk.value("bath.setpoint"), Some(&f(22.0)));
}

#[test]
fn a_lab_loaded_from_the_example_files_passes_conformance() {
    let mut lab = load_lab(&[bath_path(), laser_path()]).unwrap();
    assert_eq!(
        lab.discover().unwrap(),
        vec!["mock-laser-01".to_string(), "mock-thermal-01".to_string()],
        "devices come back in id order, as on the mock"
    );
    assert!(lab.journal.is_empty());
    let results = run_conformance(&mut lab);
    assert!(all_pass(&results), "{}", report(&results));
    // Neither device has a destructive channel: the grant check cannot run
    // and says so rather than passing.
    for r in results.iter().filter(|r| !r.passed) {
        assert!(
            r.skipped && !r.detail.trim().is_empty(),
            "{}",
            report(&results)
        );
    }
    let c14 = results.iter().find(|r| r.id == "C14").expect("C14 ran");
    assert!(
        c14.skipped && c14.detail.contains("no destructive channel"),
        "{}",
        c14.detail
    );

    // An empty list is an empty lab.
    assert!(load_lab(&[]).unwrap().discover().unwrap().is_empty());
}

// ── 2. A gallery of bad specs, one error each ──────────────────────────

/// A valid bath spec as JSON, to be broken one field at a time.
fn bath_json() -> Value {
    serde_json::to_value(DeviceSpec {
        manifest: mock_thermal(),
        state: [
            ("bath.temperature".to_string(), json!(22.0)),
            ("bath.setpoint".to_string(), json!(22.0)),
            ("pump.duty".to_string(), json!(0.0)),
        ]
        .into_iter()
        .collect(),
        lag: vec![LagSpec {
            actual: "bath.temperature".to_string(),
            source: "bath.setpoint".to_string(),
            tau_s: 20.0,
        }],
    })
    .unwrap()
}

fn parse_err(v: Value) -> MhsError {
    parse_device(&v.to_string()).unwrap_err()
}

#[test]
fn a_well_formed_spec_parses() {
    // Control for the gallery: the unmodified spec builds the mock bath.
    let dev = parse_device(&bath_json().to_string()).unwrap();
    assert_eq!(dev.manifest(), &mock_thermal());
}

#[test]
fn an_unknown_top_level_field_is_refused() {
    let mut v = bath_json();
    v["colour"] = json!("blue");
    let e = parse_err(v);
    assert!(
        matches!(&e, MhsError::Transport(s) if s.starts_with("json: ") && s.contains("unknown field `colour`") && s.contains("`lag`")),
        "{e:?}"
    );
}

#[test]
fn an_unknown_field_inside_a_lag_pair_is_refused_too() {
    let mut v = bath_json();
    v["lag"][0]["tau"] = json!(20.0);
    let e = parse_err(v);
    assert!(
        matches!(&e, MhsError::Transport(s) if s.starts_with("json: ") && s.contains("unknown field `tau`")),
        "{e:?}"
    );
}

#[test]
fn a_missing_manifest_is_refused() {
    let e = parse_err(json!({ "state": {} }));
    assert!(
        matches!(&e, MhsError::Transport(s) if s.starts_with("json: ") && s.contains("missing field `manifest`")),
        "{e:?}"
    );
}

#[test]
fn an_invalid_manifest_is_refused_before_anything_is_served() {
    // pump.duty loses both its range and its channel limit: an unbounded
    // actuator. `validate` rejects it and so does the loader.
    let mut v = bath_json();
    v["manifest"]["writable"][1]["range"] = Value::Null;
    v["manifest"]["safety"]["channel_limits"]
        .as_object_mut()
        .unwrap()
        .remove("pump.duty");
    let e = parse_err(v);
    assert!(
        matches!(&e, MhsError::Transport(s) if s.starts_with("invalid manifest: ") && s.contains("pump.duty")),
        "{e:?}"
    );
}

#[test]
fn a_state_key_that_is_not_a_channel_is_refused() {
    let mut v = bath_json();
    v["state"]["bath.temp"] = json!(22.0);
    let e = parse_err(v);
    assert!(
        matches!(&e, MhsError::BadValue(s) if s == "state key 'bath.temp' is not a channel of mock-thermal-01"),
        "{e:?}"
    );
}

#[test]
fn a_state_value_of_the_wrong_kind_is_refused() {
    let mut v = bath_json();
    v["state"]["bath.setpoint"] = json!("hot");
    let e = parse_err(v);
    assert!(
        matches!(&e, MhsError::BadValue(s) if s.contains("bath.setpoint") && s.contains("channel is Number, got Str(\"hot\")")),
        "{e:?}"
    );
    // A JSON `null` is not a value either: leave the channel out instead.
    let mut v = bath_json();
    v["state"]["bath.setpoint"] = Value::Null;
    let e = parse_err(v);
    assert!(
        matches!(&e, MhsError::BadValue(s) if s.contains("got Null")),
        "{e:?}"
    );
    // Nor is a container.
    let mut v = bath_json();
    v["state"]["bath.setpoint"] = json!([22.0]);
    let e = parse_err(v);
    assert!(
        matches!(&e, MhsError::BadValue(s) if s.starts_with("state key 'bath.setpoint': ") && s.contains("arrays are not MHS values")),
        "{e:?}"
    );
}

#[test]
fn a_non_finite_tau_is_refused() {
    // Strict JSON cannot spell NaN, so a non-finite time constant arrives
    // the other way a spec can: built in Rust. It goes through the same
    // `build` step a parsed file does.
    let spec = DeviceSpec {
        manifest: mock_thermal(),
        state: [
            ("bath.temperature".to_string(), json!(22.0)),
            ("bath.setpoint".to_string(), json!(22.0)),
        ]
        .into_iter()
        .collect(),
        lag: vec![LagSpec {
            actual: "bath.temperature".to_string(),
            source: "bath.setpoint".to_string(),
            tau_s: f64::NAN,
        }],
    };
    let e = spec.build().unwrap_err();
    assert!(
        matches!(&e, MhsError::BadValue(s) if s.starts_with("lag.tau_s must be a finite positive number, got NaN")),
        "{e:?}"
    );
}

#[test]
fn a_non_positive_tau_is_refused() {
    for tau in [0.0, -1.0] {
        let mut v = bath_json();
        v["lag"][0]["tau_s"] = json!(tau);
        let e = parse_err(v);
        assert!(
            matches!(&e, MhsError::BadValue(s) if s.starts_with("lag.tau_s must be a finite positive number")),
            "{tau}: {e:?}"
        );
    }
}

#[test]
fn a_lag_endpoint_that_is_not_a_channel_is_refused() {
    let mut v = bath_json();
    v["lag"][0]["source"] = json!("bath.goal");
    let e = parse_err(v);
    assert!(
        matches!(&e, MhsError::BadValue(s) if s == "lag.source 'bath.goal' is not a channel of mock-thermal-01"),
        "{e:?}"
    );
    let mut v = bath_json();
    v["lag"][0]["actual"] = json!("temperature");
    let e = parse_err(v);
    assert!(
        matches!(&e, MhsError::BadValue(s) if s == "lag.actual 'temperature' is not a channel of mock-thermal-01"),
        "{e:?}"
    );
}

#[test]
fn text_that_is_not_json_is_refused() {
    for text in [
        "this is not json",
        "",
        "{\"manifest\": ",
        "[1, 2, 3]",
        "null",
    ] {
        let e = parse_device(text).unwrap_err();
        assert!(
            matches!(&e, MhsError::Transport(s) if s.starts_with("json: ")),
            "{text:?}: {e:?}"
        );
    }
}

#[test]
fn a_file_that_does_not_exist_is_a_transport_error() {
    let missing = examples_dir().join("no-such-device.json");
    let e = load_device(&missing).unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(s) if s.starts_with(&format!("{}: io: ", missing.display()))),
        "{e:?}"
    );
    let e = load_lab(&[bath_path(), missing.clone()]).unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(s) if s.starts_with(&format!("{}: io: ", missing.display()))),
        "{e:?}"
    );
}

#[test]
fn a_bad_file_names_the_file_in_its_error() {
    let dir = std::env::temp_dir().join(format!("quilt-mhs-file-device-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bad-state.json");
    let mut v = bath_json();
    v["state"]["bath.temp"] = json!(22.0);
    std::fs::write(&path, v.to_string()).unwrap();

    let e = load_device(&path).unwrap_err();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        e,
        MhsError::BadValue(format!(
            "{}: state key 'bath.temp' is not a channel of mock-thermal-01",
            path.display()
        )),
        "the file is named in front of the message and the kind is kept"
    );
}

#[test]
fn the_same_device_in_two_files_is_refused_naming_the_second_file() {
    let e = load_lab(&[bath_path(), laser_path(), bath_path()]).unwrap_err();
    assert!(
        matches!(&e, MhsError::BadValue(s) if *s == format!("{}: duplicate device id 'mock-thermal-01'", bath_path().display())),
        "{e:?}"
    );
}

// ── 3. A file device behaves like the mock ─────────────────────────────

#[test]
fn a_file_device_refuses_out_of_range_writes_like_the_mock() {
    let mut lab = load_lab(&[bath_path()]).unwrap();
    let bath = "mock-thermal-01".to_string();
    assert_eq!(
        lab.write(&bath, "bath.setpoint", f(150.0)),
        Err(MhsError::SafetyViolation(
            "mock-thermal-01:bath.setpoint".into(),
            "value Float(150.0) outside declared range (0.0, 100.0)".into()
        ))
    );
    assert_eq!(num(&mut lab, &bath, "bath.setpoint"), 22.0, "unchanged");
    assert!(matches!(
        lab.write(&bath, "bath.setpoint", MhsValue::Str("hot".into())),
        Err(MhsError::BadValue(_))
    ));
    assert!(matches!(
        lab.write(&bath, "bath.temperature", f(30.0)),
        Err(MhsError::Unknown(_))
    ));
}

#[test]
fn an_abort_parks_and_latches_a_file_device() {
    let mut lab = load_lab(&[bath_path(), laser_path()]).unwrap();
    let bath = "mock-thermal-01".to_string();
    lab.write(&bath, "bath.setpoint", f(60.0)).unwrap();
    lab.write(&bath, "pump.duty", f(50.0)).unwrap();
    let receipt = lab.abort(&bath, "operator estop").unwrap();
    assert!(receipt.latched);
    // Parked at the floor of a zero-anchored range …
    assert_eq!(num(&mut lab, &bath, "bath.setpoint"), 0.0);
    assert_eq!(num(&mut lab, &bath, "pump.duty"), 0.0);
    // … and latched with the operator's reason.
    assert!(matches!(
        lab.write(&bath, "bath.setpoint", f(30.0)),
        Err(MhsError::Aborted(ref r)) if r == "operator estop"
    ));
    let dev = lab.device(&bath).unwrap();
    assert!(dev.is_latched());
    assert_eq!(dev.latch_reason(), Some("operator estop"));
    // The laser, never aborted, is untouched.
    assert_eq!(num(&mut lab, "mock-laser-01", "piezo.target"), 75.0);
}

#[test]
fn a_disturbance_on_a_readable_channel_is_journaled() {
    let mut lab = load_lab(&[bath_path(), laser_path()]).unwrap();
    let bath = "mock-thermal-01".to_string();
    let writes = lab.write_count();
    let sample = lab.disturb(&bath, "bath.temperature", f(45.0)).unwrap();
    assert_eq!(sample.value, f(45.0));
    assert_eq!(sample.t, lab.clock);
    assert_eq!(num(&mut lab, &bath, "bath.temperature"), 45.0);
    assert_eq!(lab.write_count(), writes, "a disturbance is not a command");
    assert_eq!(
        lab.journal
            .iter()
            .filter(|e| matches!(e, JournalEntry::Disturb { .. }))
            .count(),
        1
    );
    assert!(matches!(
        lab.journal.iter().find(|e| matches!(e, JournalEntry::Disturb { .. })),
        Some(JournalEntry::Disturb { device, channel, value, t })
            if device == &bath && channel == "bath.temperature" && *value == f(45.0) && *t == 0.0
    ));
    // Through the trait too, which is how a scenario reaches it.
    let sample = MhsClient::disturb(&mut lab, &bath, "bath.temperature", f(46.0)).unwrap();
    assert_eq!(sample.value, f(46.0));
    // Physics cannot put a string where a number belongs.
    assert!(matches!(
        lab.disturb(&bath, "bath.temperature", MhsValue::Str("cold".into())),
        Err(MhsError::BadValue(_))
    ));
}

/// The same commands, the same world: a lab loaded from the two example
/// files answers exactly what the mock lab answers, step for step.
#[test]
fn a_file_lab_answers_exactly_what_the_mock_answers() {
    let mut from_files = load_lab(&[bath_path(), laser_path()]).unwrap();
    let mut mock = MockMHS::new();

    let script = [
        ("mock-thermal-01", "bath.setpoint", 80.0),
        ("mock-laser-01", "piezo.target", 120.0),
        ("mock-laser-01", "current.ma_target", 0.0),
    ];
    for (device, channel, value) in script {
        let a = from_files.write(&device.to_string(), channel, f(value));
        let b = mock.write(&device.to_string(), channel, f(value));
        assert_eq!(a, b, "{device}:{channel}");
    }
    for dt in [0.02, 0.08, 5.0, 20.0] {
        assert_eq!(from_files.tick(dt), mock.tick(dt));
        for (device, channel) in [
            ("mock-thermal-01", "bath.temperature"),
            ("mock-laser-01", "piezo.voltage"),
            ("mock-laser-01", "lock.state"),
        ] {
            let a = from_files.read(&device.to_string(), channel);
            let b = mock.read(&device.to_string(), channel);
            assert_eq!(a, b, "after +{dt}: {device}:{channel}");
        }
    }
    // The file's lag pair is live: the piezo has followed its target.
    let voltage = num(&mut from_files, "mock-laser-01", "piezo.voltage");
    assert!(voltage > 119.9, "piezo.voltage = {voltage}");
    // Abort parks both the same way.
    for (device, channel) in [
        ("mock-thermal-01", "bath.setpoint"),
        ("mock-laser-01", "piezo.target"),
    ] {
        let id = device.to_string();
        assert_eq!(from_files.abort(&id, "estop"), mock.abort(&id, "estop"));
        assert_eq!(from_files.read(&id, channel), mock.read(&id, channel));
    }
}

/// The schema a vendor validates a device file against is generated from
/// the same type the loader parses, so it cannot drift — and it refuses
/// unknown fields exactly as `deny_unknown_fields` does at load time.
#[test]
fn the_device_spec_schema_is_generated_from_the_type_and_is_closed() {
    let schema = serde_json::to_value(schemars::schema_for!(DeviceSpec)).unwrap();
    assert_eq!(schema["additionalProperties"], Value::Bool(false));
    assert_eq!(
        schema["required"],
        json!(["manifest"]),
        "state and lag are optional"
    );
    for field in ["manifest", "state", "lag"] {
        assert!(schema["properties"].get(field).is_some(), "{field}");
    }
    let lag = serde_json::to_value(schemars::schema_for!(LagSpec)).unwrap();
    assert_eq!(lag["additionalProperties"], Value::Bool(false));
    assert_eq!(lag["required"], json!(["actual", "source", "tau_s"]));
}

/// `state` and `lag` are optional: a manifest on its own is a device,
/// with every ranged writable parked and nothing moving until written.
#[test]
fn a_manifest_alone_is_a_device() {
    let manifest = serde_json::to_value(mock_thermal()).unwrap();
    let dev: SimDevice = parse_device(&json!({ "manifest": manifest }).to_string()).unwrap();
    assert_eq!(
        dev.value("bath.setpoint"),
        Some(&f(0.0)),
        "parked at the floor"
    );
    assert_eq!(dev.value("pump.duty"), Some(&f(0.0)));
    assert_eq!(
        dev.value("bath.temperature"),
        None,
        "readable, never parked, reads Null"
    );
}
