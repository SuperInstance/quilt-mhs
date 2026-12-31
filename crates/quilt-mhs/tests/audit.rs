#![cfg(feature = "audit")]
//! The audit log, pinned from outside the crate: what a session leaves
//! behind, that the chain verifies and round-trips, what tampering it
//! detects and what it cannot, that the wrapper is transparent, and the
//! exact bytes a record's hash is taken over.

use quilt_mhs::audit::{AuditError, AuditLog, AuditOp, Outcome};
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::conformance::{report, run_conformance};
use quilt_mhs::mhs::mock::{JournalEntry, MockMHS};
use quilt_mhs::mhs::types::*;
use serde_json::json;
use sha2::{Digest, Sha256};

const ARM: &str = "mock-arm-01";
const THERMAL: &str = "mock-thermal-01";
const LASER: &str = "mock-laser-01";

const SIX: [&str; 6] = [
    "mock-arm-01",
    "mock-incubator-01",
    "mock-laser-01",
    "mock-microscope-01",
    "mock-plate-handler-01",
    "mock-thermal-01",
];

fn f(x: f64) -> MhsValue {
    MhsValue::Float(x)
}

fn id(name: &str) -> DeviceId {
    name.to_string()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of `text`, as 64 lowercase hex digits — computed here, not
/// through the crate, so the hash recipe is pinned from outside it.
fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

/// The session every test reads: one call per method the task names, in
/// this order — discover, read, a write that lands, a write that is
/// refused, a grant, a destructive write, an abort, a poll, a disturbance,
/// a preflight.
fn session(log: &mut AuditLog<MockMHS>) {
    log.discover().unwrap();
    log.read(&id(THERMAL), "bath.temperature").unwrap();
    log.write(&id(THERMAL), "bath.setpoint", f(65.0)).unwrap();
    assert!(log.write(&id(THERMAL), "bath.setpoint", f(150.0)).is_err());
    log.hold_grant(&id(ARM), "gripper.cmd").unwrap();
    log.write(&id(ARM), "gripper.cmd", f(1.0)).unwrap();
    log.abort(&id(ARM), "audit test").unwrap();
    log.poll(1.0).unwrap();
    log.disturb(&id(LASER), "lock.state", f(1.0)).unwrap();
    log.preflight(&id(THERMAL), "bath.setpoint", f(70.0))
        .unwrap();
}

fn session_log() -> AuditLog<MockMHS> {
    let mut log = AuditLog::new(MockMHS::new());
    session(&mut log);
    log
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

fn join(lines: &[String]) -> String {
    let mut text = String::new();
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// Load `text` and keep only whether it loaded: the log itself is not
/// comparable (the transport behind it is not), the error is.
fn load(text: &str) -> Result<(), AuditError> {
    AuditLog::<MockMHS>::from_jsonl(text).map(|_| ())
}

/// Number the lines 1, 2, 3… again, as an editor hiding a removal would.
/// Each record's `hash` is left alone.
fn renumber(lines: &mut [String]) {
    for (index, line) in lines.iter_mut().enumerate() {
        let old = json_u64(line, "seq");
        *line = line.replace(
            &format!("\"seq\":{old},"),
            &format!("\"seq\":{},", index + 1),
        );
    }
}

/// A member of a line, as a number.
fn json_u64(line: &str, member: &str) -> u64 {
    let value: serde_json::Value = serde_json::from_str(line).expect("a line is JSON");
    value[member].as_u64().expect("the member is a number")
}

/// The 32 bytes 64 hex digits name.
fn unhex(text: &str) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    for (index, pair) in text.as_bytes().chunks_exact(2).enumerate() {
        let digit = |b: u8| (b as char).to_digit(16).expect("a hex digit") as u8;
        bytes[index] = digit(pair[0]) << 4 | digit(pair[1]);
    }
    bytes
}

/// Rebuild the chain of `lines` from `first` on with the recipe the module
/// documents: `prev_hash` linked, `hash` recomputed. The result is a
/// consistent log, whatever was edited before `rechain` was called — which
/// is exactly what an editor with the recipe can produce, and why a
/// consistent log is not by itself an untouched one.
fn rechain(lines: &mut [String], first: usize) {
    let mut prev = if first == 0 {
        [0u8; 32]
    } else {
        unhex(&json_str(&lines[first - 1], "hash"))
    };
    for line in lines[first..].iter_mut() {
        let mut value: serde_json::Value = serde_json::from_str(line).expect("a line is JSON");
        value["prev_hash"] = json!(hex(&prev));
        let input = json!({
            "seq": value["seq"],
            "wall_ms": value["wall_ms"],
            "op": value["op"],
            "outcome": value["outcome"],
            "prev_hash": value["prev_hash"],
        });
        let hash = sha256_hex(&serde_json::to_string(&input).unwrap());
        value["hash"] = json!(hash);
        *line = serde_json::to_string(&value).unwrap();
        prev = unhex(&hash);
    }
}

/// A member of a line, as text.
fn json_str(line: &str, member: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(line).expect("a line is JSON");
    value[member]
        .as_str()
        .expect("the member is a string")
        .to_owned()
}

// ── 1. What a session leaves behind ───────────────────────────────────

#[test]
fn a_session_is_recorded_call_by_call_in_order() {
    let log = session_log();
    let ops: Vec<AuditOp> = log.records().iter().map(|r| r.op.clone()).collect();
    let expected = vec![
        AuditOp::Discover,
        AuditOp::Read {
            device: id(THERMAL),
            channel: "bath.temperature".into(),
        },
        AuditOp::Write {
            device: id(THERMAL),
            channel: "bath.setpoint".into(),
            value: f(65.0),
        },
        AuditOp::Write {
            device: id(THERMAL),
            channel: "bath.setpoint".into(),
            value: f(150.0),
        },
        AuditOp::HoldGrant {
            device: id(ARM),
            channel: "gripper.cmd".into(),
        },
        AuditOp::Write {
            device: id(ARM),
            channel: "gripper.cmd".into(),
            value: f(1.0),
        },
        AuditOp::Abort {
            device: id(ARM),
            reason: "audit test".into(),
        },
        AuditOp::Poll { dt: 1.0 },
        AuditOp::Disturb {
            device: id(LASER),
            channel: "lock.state".into(),
            value: f(1.0),
        },
        AuditOp::Preflight {
            device: id(THERMAL),
            channel: "bath.setpoint".into(),
            value: f(70.0),
        },
    ];
    assert_eq!(ops, expected);
    assert_eq!(log.records().len(), 10);

    let records = log.records();
    // A refused write is recorded with what was asked, not with a sample.
    assert!(matches!(
        &records[3].outcome,
        Outcome::Err { kind, message }
            if kind == "safety_violation" && message.contains("bath.setpoint") && message.contains("range")
    ));
    // The grant calls have no result: `null`.
    assert_eq!(records[4].outcome, Outcome::Ok(json!(null)));
    // A disturbance is a record under its own name, with the sample
    // physics produced — never mistaken for a write.
    assert!(matches!(
        &records[8].outcome,
        Outcome::Ok(v) if v["device"] == LASER && v["channel"] == "lock.state" && v["value"] == 1.0
    ));
    // A preflight is recorded with the answer that was given.
    assert!(matches!(
        &records[9].outcome,
        Outcome::Ok(v) if v["accepted"] == true && v["requires_grant"] == false
    ));
}

#[test]
fn a_recorded_sample_has_a_natural_value_and_the_device_clock() {
    let log = session_log();
    let Outcome::Ok(sample) = &log.records()[2].outcome else {
        panic!("the accepted write is recorded as a value");
    };
    assert_eq!(
        sample,
        &json!({
            "device": THERMAL,
            "channel": "bath.setpoint",
            "value": 65.0,
            "t": 0.0,
        })
    );
    // The read before it saw the bath at its initial 22 °C.
    let Outcome::Ok(read) = &log.records()[1].outcome else {
        panic!("a read is recorded as a value");
    };
    assert_eq!(read["value"], json!(22.0));
    // The poll recorded the clock it returned.
    assert_eq!(log.records()[7].outcome, Outcome::Ok(json!(1.0)));
    // The abort recorded its receipt.
    assert!(matches!(
        &log.records()[6].outcome,
        Outcome::Ok(v) if v["latched"] == true && v["reason"] == "audit test" && v["device"] == ARM
    ));
}

#[test]
fn the_discovery_is_recorded_as_the_list_it_returned() {
    let mut log = AuditLog::new(MockMHS::new());
    log.discover().unwrap();
    assert_eq!(
        log.records()[0].outcome,
        Outcome::Ok(json!(SIX.iter().map(|s| s.to_string()).collect::<Vec<_>>()))
    );
}

#[test]
fn every_method_is_recorded_under_its_own_name() {
    let mut log = AuditLog::new(MockMHS::new());
    log.manifest(&id(ARM)).unwrap();
    log.run_program(vec![
        Command {
            device: id(THERMAL),
            channel: "pump.duty".into(),
            value: f(50.0),
        },
        Command {
            device: id(THERMAL),
            channel: "bath.setpoint".into(),
            value: f(70.0),
        },
    ])
    .unwrap();
    log.release_grant(&id(ARM), "gripper.cmd").unwrap();
    let ops: Vec<String> = log
        .records()
        .iter()
        .map(|r| serde_json::to_string(&r.op).unwrap())
        .collect();
    assert_eq!(
        ops,
        vec![
            r#"{"Manifest":{"device":"mock-arm-01"}}"#.to_string(),
            r#"{"RunProgram":{"steps":[{"device":"mock-thermal-01","channel":"pump.duty","value":{"Float":50.0}},{"device":"mock-thermal-01","channel":"bath.setpoint","value":{"Float":70.0}}]}}"#.to_string(),
            r#"{"ReleaseGrant":{"device":"mock-arm-01","channel":"gripper.cmd"}}"#.to_string(),
        ]
    );
    // The manifest is recorded as the device declared it.
    assert!(matches!(
        &log.records()[0].outcome,
        Outcome::Ok(v) if v["device_id"] == ARM && v["writable"].is_array() && v["safety"]["destructive_requires_grant"] == true
    ));
    // A program's receipt says how many steps landed.
    assert!(matches!(
        &log.records()[1].outcome,
        Outcome::Ok(v) if v["accepted_steps"] == 2 && v["completed"] == true
    ));
    assert_eq!(log.records()[2].outcome, Outcome::Ok(json!(null)));
}

// ── 2. Verify and round-trip ──────────────────────────────────────────

#[test]
fn a_log_verifies_and_round_trips_exactly() {
    let log = session_log();
    assert_eq!(log.verify(), Ok(()));

    let text = log.to_jsonl();
    let mut loaded = AuditLog::<MockMHS>::from_jsonl(&text).unwrap();
    assert_eq!(loaded.records(), log.records());
    assert_eq!(loaded.to_jsonl(), text);

    // A loaded log continues the chain from the record it ended with.
    loaded.read(&id(THERMAL), "bath.setpoint").unwrap();
    assert_eq!(loaded.verify(), Ok(()));
    assert_eq!(loaded.records().len(), 11);
    assert_eq!(loaded.records()[10].seq, 11);
    assert_eq!(loaded.records()[10].prev_hash, log.head());
    assert_eq!(loaded.head(), loaded.records()[10].hash);
}

#[test]
fn an_empty_log_verifies_and_has_the_zero_head() {
    let log: AuditLog<MockMHS> = AuditLog::new(MockMHS::new());
    assert_eq!(log.verify(), Ok(()));
    assert_eq!(log.head(), [0u8; 32]);
    assert_eq!(log.to_jsonl(), "");
    let loaded = AuditLog::<MockMHS>::from_jsonl("").unwrap();
    assert!(loaded.records().is_empty());
    // The final newline is optional; a blank line is not a record.
    assert!(AuditLog::<MockMHS>::from_jsonl("\n").is_err());
}

#[test]
fn the_final_newline_is_optional() {
    let text = session_log().to_jsonl();
    assert!(text.ends_with('\n'));
    let without = text.trim_end_matches('\n').to_string();
    let loaded = AuditLog::<MockMHS>::from_jsonl(&without).unwrap();
    assert_eq!(loaded.to_jsonl(), text);
}

// ── 3. Tampering ──────────────────────────────────────────────────────

#[test]
fn a_changed_field_fails_its_record() {
    let lines = lines(&session_log().to_jsonl());
    let third = &lines[2];
    assert!(third.contains(r#"{"Float":65.0}"#));
    assert!(third.contains(r#""value":65.0"#));
    let tampers = [
        // the value that was asked for
        third.replace(r#"{"Float":65.0}"#, r#"{"Float":99.0}"#),
        // the value the device answered with
        third.replace(r#""value":65.0"#, r#""value":99.0"#),
        // the wall clock
        third.replace(r#""wall_ms":"#, r#""wall_ms":9"#),
        // the device
        third.replace(THERMAL, "mock-incubator-01"),
    ];
    for tampered in tampers {
        assert_ne!(tampered, *third, "the edit must change the line");
        let mut edited = lines.clone();
        edited[2] = tampered;
        assert_eq!(
            load(&join(&edited)),
            Err(AuditError::HashMismatch { seq: 3 }),
        );
    }
}

#[test]
fn a_removed_middle_record_is_a_gap() {
    let mut lines = lines(&session_log().to_jsonl());
    lines.remove(4); // record 5, the grant
    assert_eq!(
        load(&join(&lines)),
        Err(AuditError::Gap {
            expected: 5,
            found: 6
        }),
    );
    // Renumbered to hide the gap, the chain still breaks: the record that
    // was 6 does not follow the record that is 4.
    renumber(&mut lines);
    assert_eq!(
        load(&join(&lines)),
        Err(AuditError::HashMismatch { seq: 5 }),
    );
}

#[test]
fn swapped_records_are_detected_even_once_renumbered() {
    let mut lines = lines(&session_log().to_jsonl());
    lines.swap(6, 7); // the abort and the poll
    assert_eq!(
        load(&join(&lines)),
        Err(AuditError::Gap {
            expected: 7,
            found: 8
        }),
    );
    renumber(&mut lines);
    assert_eq!(
        load(&join(&lines)),
        Err(AuditError::HashMismatch { seq: 7 }),
    );
}

#[test]
fn a_removed_beginning_cannot_be_hidden() {
    let mut lines = lines(&session_log().to_jsonl());
    lines.remove(0);
    assert_eq!(
        load(&join(&lines)),
        Err(AuditError::Gap {
            expected: 1,
            found: 2
        }),
    );
    // Numbered from 1 again, its `prev_hash` is still the hash of the
    // record that was removed, not the zero a first record must carry.
    renumber(&mut lines);
    assert_eq!(
        load(&join(&lines)),
        Err(AuditError::HashMismatch { seq: 1 }),
    );
}

/// The limit, stated plainly. A log cut at its end verifies: nothing in a
/// chain says how long it was. What makes the cut visible is a head pinned
/// while the records were still there.
#[test]
fn a_truncated_tail_verifies_unless_the_head_was_pinned() {
    let log = session_log();
    let pinned = log.head();
    assert_eq!(pinned, log.records()[9].hash);

    let mut lines = lines(&log.to_jsonl());
    lines.truncate(6);
    let cut = AuditLog::<MockMHS>::from_jsonl(&join(&lines)).unwrap();
    assert_eq!(cut.verify(), Ok(()), "a shorter chain is still a chain");
    assert_ne!(cut.head(), pinned);
    let error = cut.verify_against(&pinned).unwrap_err();
    assert!(matches!(&error, AuditError::Verify(why)
        if why.contains(&hex(&pinned)) && why.contains(&hex(&cut.head()))));
    // Against its own head the whole log verifies.
    assert_eq!(log.verify_against(&pinned), Ok(()));
}

#[test]
fn the_chain_is_checked_before_the_clock() {
    // Record 3 stamped AFTER record 4, with every hash recomputed so the
    // chain is intact: the error is then the clock's, and it names the
    // record whose timestamp is the earlier one.
    let mut lines = lines(&session_log().to_jsonl());
    let later = json_u64(&lines[3], "wall_ms") + 5;
    lines[2] = lines[2].replace(
        &format!(r#""wall_ms":{},"#, json_u64(&lines[2], "wall_ms")),
        &format!(r#""wall_ms":{later},"#),
    );
    rechain(&mut lines, 2);
    assert_eq!(
        load(&join(&lines)),
        Err(AuditError::ClockWentBackwards { seq: 4 }),
    );
}

/// What no chain can see: the same recipe that builds a log rebuilds one.
/// Records removed and the rest re-hashed make a log that verifies — which
/// is why the head is pinned elsewhere.
#[test]
fn a_rebuilt_log_verifies_and_only_the_pinned_head_knows() {
    let log = session_log();
    let pinned = log.head();
    let mut lines = lines(&log.to_jsonl());
    lines.remove(4);
    renumber(&mut lines);
    rechain(&mut lines, 4);
    let rebuilt = AuditLog::<MockMHS>::from_jsonl(&join(&lines)).unwrap();
    assert_eq!(rebuilt.verify(), Ok(()));
    assert!(matches!(
        rebuilt.verify_against(&pinned),
        Err(AuditError::Verify(_))
    ));
}

#[test]
fn a_line_that_is_not_a_record_is_refused() {
    let text = session_log().to_jsonl();
    let good = lines(&text);
    let cases: Vec<(String, &str)> = vec![
        ("not json\n".to_string(), "line 1"),
        (format!("{text}\n"), "line 11 is blank"),
        (format!("{}\n\n{}", good[0], good[1]), "line 2 is blank"),
        (
            good[0].replace(r#""prev_hash":"0000"#, r#""prev_hash":"000O"#),
            "prev_hash is not 64 lowercase hex digits",
        ),
        (
            good[0].replace(
                &format!(r#""hash":"{}""#, json_str(&good[0], "hash")),
                &format!(r#""hash":"{}""#, "F".repeat(64)),
            ),
            "hash is not 64 lowercase hex digits",
        ),
        (
            format!("{},\"extra\":1}}", good[0].trim_end_matches('}')),
            "unknown field",
        ),
        (
            good[2].replace(r#"{"Float":65.0}"#, r#"{"Float":null}"#),
            "not a value",
        ),
        (
            good[2].replace(r#"{"Float":65.0}"#, r#"{"Float":"NaN"}"#),
            "not a value",
        ),
    ];
    for (text, why) in cases {
        match AuditLog::<MockMHS>::from_jsonl(&text) {
            Err(AuditError::Malformed(message)) => {
                assert!(message.contains(why), "{why:?} not in {message:?}")
            }
            other => panic!("{text:?}: expected Malformed({why:?}), got {other:?}"),
        }
    }
}

// ── 4. Transparency ───────────────────────────────────────────────────

#[test]
fn conformance_through_the_log_is_identical_to_conformance_around_it() {
    let direct = report(&run_conformance(&mut MockMHS::new()));
    let logged = report(&run_conformance(&mut AuditLog::new(MockMHS::new())));
    assert_eq!(logged, direct);

    // ...and the suite's whole session is a log that verifies and loads.
    let mut log = AuditLog::new(MockMHS::new());
    run_conformance(&mut log);
    assert!(!log.records().is_empty());
    assert_eq!(log.verify(), Ok(()));
    let text = log.to_jsonl();
    let loaded = AuditLog::<MockMHS>::from_jsonl(&text).unwrap();
    // As text: the suite writes NaN, and a record holding it never equals
    // another under `==`.
    assert_eq!(loaded.to_jsonl(), text);
}

#[test]
fn the_log_returns_exactly_what_the_transport_returns() {
    let mut log = AuditLog::new(MockMHS::new());
    let mut bare = MockMHS::new();
    let refused = log.write(&id(THERMAL), "bath.setpoint", f(150.0));
    assert_eq!(
        refused,
        bare.write(&id(THERMAL), "bath.setpoint", f(150.0)),
        "the error must pass through unchanged, variant and payload"
    );
    let unknown = log.read(&id("mock-arm-99"), "joint1.angle");
    assert_eq!(unknown, bare.read(&id("mock-arm-99"), "joint1.angle"));
    let refused = log.write(&id(ARM), "gripper.cmd", f(1.0));
    assert_eq!(refused, bare.write(&id(ARM), "gripper.cmd", f(1.0)));
    assert_eq!(
        refused.unwrap_err().to_string(),
        "interlock grant required: mock-arm-01:gripper.cmd is destructive"
    );
    // The outcomes record the same errors by class and message.
    assert_eq!(
        log.records()[0].outcome,
        Outcome::Err {
            kind: "safety_violation".into(),
            message: "safety violation on mock-thermal-01:bath.setpoint: value Float(150.0) outside declared range (0.0, 100.0)".into(),
        }
    );
    assert_eq!(
        log.records()[1].outcome,
        Outcome::Err {
            kind: "unknown".into(),
            message: "unknown device or channel: mock-arm-99".into(),
        }
    );
    assert_eq!(
        log.records()[2].outcome,
        Outcome::Err {
            kind: "grant_required".into(),
            message: "interlock grant required: mock-arm-01:gripper.cmd is destructive".into(),
        }
    );
}

#[test]
fn the_transport_is_reachable_and_its_state_is_the_log_s() {
    let mut log = AuditLog::new(MockMHS::new());
    // Operator-side, off the trait, and therefore not recorded.
    log.inner_mut().clear_abort(&id(ARM)).unwrap();
    assert!(log.records().is_empty());

    log.abort(&id(ARM), "audit test").unwrap();
    assert!(log.inner().device(&id(ARM)).unwrap().is_latched());

    let lab = log.into_inner();
    assert!(lab.device(&id(ARM)).unwrap().is_latched());
    let aborts = lab
        .journal
        .iter()
        .filter(|e| matches!(e, JournalEntry::Abort { .. }))
        .count();
    assert_eq!(aborts, 1);
}

// ── 5. Time and numbering ─────────────────────────────────────────────

#[test]
fn records_are_numbered_from_1_and_the_clock_never_goes_back() {
    let log = session_log();
    for (index, record) in log.records().iter().enumerate() {
        assert_eq!(record.seq, index as u64 + 1);
    }
    for pair in log.records().windows(2) {
        assert!(pair[1].wall_ms >= pair[0].wall_ms);
    }
    assert_eq!(log.records()[0].prev_hash, [0u8; 32]);
    // After 2020-09-13 (the date this crate's design notes begin), which
    // is only a sanity bound on the epoch conversion.
    assert!(log.records()[0].wall_ms > 1_600_000_000_000);
}

// ── 6. The shape of the log ───────────────────────────────────────────

#[test]
fn the_log_is_one_compact_object_per_line_with_lowercase_hex_hashes() {
    let log = session_log();
    let text = log.to_jsonl();
    assert!(text.ends_with('\n'));
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), log.records().len());

    for (index, line) in lines.iter().enumerate() {
        let value: serde_json::Value = serde_json::from_str(line).expect("a line is JSON");
        // Compact: re-serializing what was parsed (which sorts `hash` to
        // the front, where the line keeps it last) is exactly as long as
        // the line, so the line carries no whitespace a compact writer
        // would leave out.
        assert_eq!(serde_json::to_string(&value).unwrap().len(), line.len());
        // Members in the documented order: sorted, `hash` last.
        let order = ["op", "outcome", "prev_hash", "seq", "wall_ms", "hash"];
        for pair in order.windows(2) {
            let a = line.find(&format!("\"{}\":", pair[0])).unwrap();
            let b = line.find(&format!("\"{}\":", pair[1])).unwrap();
            assert!(a < b, "{line}");
        }
        let is_hex = |v: &serde_json::Value| {
            v.as_str().is_some_and(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
        };
        assert!(is_hex(&value["prev_hash"]), "{line}");
        assert!(is_hex(&value["hash"]), "{line}");
        assert_eq!(value["seq"], json!(index + 1));
        // Each record is linked to the one before it.
        let record = &log.records()[index];
        assert_eq!(value["prev_hash"], json!(hex(&record.prev_hash)));
        assert_eq!(value["hash"], json!(hex(&record.hash)));
        if index > 0 {
            assert_eq!(record.prev_hash, log.records()[index - 1].hash);
        }
    }
}

/// The hash recipe, reproduced here from nothing but the record's fields:
/// SHA-256 over the record's JSON without its `hash`, written compactly with
/// every object's members sorted by key, numbers as `serde_json` writes
/// them. An auditor's tool in another language follows exactly this — take
/// `hash` off, sort, compact, hash — and needs to know nothing about the
/// crate's types.
#[test]
fn a_records_hash_is_the_sha_256_of_its_canonical_json() {
    let log = session_log();

    // Record 1: the discovery, spelled out in full.
    let first = &log.records()[0];
    let input = format!(
        concat!(
            r#"{{"op":"Discover","outcome":{{"Ok":["mock-arm-01","mock-incubator-01","#,
            r#""mock-laser-01","mock-microscope-01","mock-plate-handler-01","mock-thermal-01"]}},"#,
            r#""prev_hash":"{}","seq":1,"wall_ms":{}}}"#
        ),
        "0".repeat(64),
        first.wall_ms,
    );
    assert_eq!(sha256_hex(&input), hex(&first.hash));

    // Record 3: the write that landed — a commanded value in the wire
    // form, a sample with a natural value, linked to record 2. Built from
    // JSON the test writes itself, in whatever member order it likes.
    let third = &log.records()[2];
    let input = serde_json::to_string(&json!({
        "seq": 3,
        "wall_ms": third.wall_ms,
        "op": {
            "Write": {
                "device": "mock-thermal-01",
                "channel": "bath.setpoint",
                "value": { "Float": 65.0 },
            }
        },
        "outcome": {
            "Ok": {
                "device": "mock-thermal-01",
                "channel": "bath.setpoint",
                "value": 65.0,
                "t": 0.0,
            }
        },
        "prev_hash": hex(&third.prev_hash),
    }))
    .unwrap();
    assert_eq!(
        input,
        format!(
            concat!(
                r#"{{"op":{{"Write":{{"channel":"bath.setpoint","device":"mock-thermal-01","#,
                r#""value":{{"Float":65.0}}}}}},"outcome":{{"Ok":{{"channel":"bath.setpoint","#,
                r#""device":"mock-thermal-01","t":0.0,"value":65.0}}}},"prev_hash":"{}","#,
                r#""seq":3,"wall_ms":{}}}"#
            ),
            hex(&third.prev_hash),
            third.wall_ms,
        )
    );
    assert_eq!(sha256_hex(&input), hex(&third.hash));
    assert_eq!(third.prev_hash, log.records()[1].hash);

    // The line is that JSON with `hash` appended: the bytes that were
    // hashed are a prefix of the line.
    let line = lines(&log.to_jsonl()).remove(2);
    let hashed = &input[..input.len() - 1];
    assert_eq!(
        line,
        format!("{hashed},\"hash\":\"{}\"}}", hex(&third.hash))
    );
}

// ── 7. Values with no JSON number ─────────────────────────────────────

/// A non-finite number has no JSON form, and the log must still carry the
/// write that asked for one: it is spelled by name, and the log loads back.
#[test]
fn a_non_finite_number_is_recorded_by_name_and_loads_back() {
    let mut log = AuditLog::new(MockMHS::new());
    assert!(log
        .write(&id(THERMAL), "bath.setpoint", f(f64::NAN))
        .is_err());
    assert!(log
        .write(&id(THERMAL), "bath.setpoint", f(f64::NEG_INFINITY))
        .is_err());
    assert!(log
        .write(&id(THERMAL), "bath.setpoint", f(f64::INFINITY))
        .is_err());
    assert!(log.poll(f64::NAN).is_err());
    log.run_program(vec![Command {
        device: id(THERMAL),
        channel: "pump.duty".into(),
        value: f(f64::INFINITY),
    }])
    .unwrap();

    let text = log.to_jsonl();
    assert!(text.contains(r#""value":{"Float":"nan"}"#));
    assert!(text.contains(r#""value":{"Float":"-inf"}"#));
    assert!(text.contains(r#""dt":"nan""#));
    // The step of the program carries the third spelling.
    assert!(text
        .contains(r#"{"channel":"pump.duty","device":"mock-thermal-01","value":{"Float":"inf"}}"#));

    // Compared as text: a record holding NaN never equals another under
    // `==`, because NaN does not equal itself.
    let loaded = AuditLog::<MockMHS>::from_jsonl(&text).unwrap();
    assert_eq!(loaded.to_jsonl(), text);
    assert_eq!(loaded.verify(), Ok(()));
    assert!(matches!(
        &loaded.records()[0].op,
        AuditOp::Write { value, .. } if value.as_f64().is_some_and(f64::is_nan)
    ));
    assert!(matches!(&loaded.records()[3].op, AuditOp::Poll { dt } if dt.is_nan()));
    // The device's answer is the one it gives every non-finite value.
    assert!(matches!(
        &loaded.records()[0].outcome,
        Outcome::Err { kind, message } if kind == "bad_value" && message.contains("NaN and infinities")
    ));
    assert!(matches!(
        &loaded.records()[3].outcome,
        Outcome::Err { kind, .. } if kind == "not_monotonic"
    ));
}

/// A string that happens to be spelled like a number is a string.
#[test]
fn a_string_named_nan_is_still_a_string() {
    let mut log = AuditLog::new(MockMHS::new());
    assert!(log
        .write(&id(THERMAL), "bath.setpoint", MhsValue::Str("nan".into()))
        .is_err());
    let text = log.to_jsonl();
    assert!(text.contains(r#""value":{"Str":"nan"}"#));
    let loaded = AuditLog::<MockMHS>::from_jsonl(&text).unwrap();
    assert!(matches!(
        &loaded.records()[0].op,
        AuditOp::Write { value: MhsValue::Str(s), .. } if s == "nan"
    ));
}

#[test]
fn an_integer_keeps_its_kind_through_the_log() {
    let mut log = AuditLog::new(MockMHS::new());
    log.write(&id(THERMAL), "bath.setpoint", MhsValue::Int(65))
        .unwrap();
    let text = log.to_jsonl();
    assert!(text.contains(r#""value":{"Int":65}"#), "{text}");
    assert!(text.contains(r#""value":65}"#), "{text}");
    let loaded = AuditLog::<MockMHS>::from_jsonl(&text).unwrap();
    assert!(matches!(
        &loaded.records()[0].op,
        AuditOp::Write {
            value: MhsValue::Int(65),
            ..
        }
    ));
}
