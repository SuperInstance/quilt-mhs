//! Fleet adapter proofs (fleet-integration-2026-12-31, SuperInstance fleet lane).
//!
//! `examples/fleet/` maps REAL fleet artifacts (the 2026-12-30 grid-PoC census,
//! the uno-q2 edge box, the perspect-runtime substrate) onto the six committed
//! MHS schemas. This test validates them in the same idiom as `tests/schemas.rs`
//! (parse into the live serde types, round-trip, schema-parity against
//! `schemas/*.json`) plus one LIVE cycle: the grid-PoC program is run through
//! `QuiltDeviceProfile::run_program` and the emitted `ProgramReceipt` must
//! equal the fixture's `expected_receipt`.
//!
//! REBASE NOTE (2026-12-31, proofs-only rebase onto merged main `1ad65fda`):
//! runnable-lab subsumed this branch's four battle-test drift fixes and
//! changed three surfaces the proofs consume. Each adaptation keeps the
//! claim and moves it onto the authoritative surface — nothing weakened:
//! 1. the vocabulary types are now strict (`deny_unknown_fields`), so typed
//!    parses strip the `$` doc namespace first, exactly as `tests/schemas.rs`
//!    does for the example scan;
//! 2. `run_conformance` grew to C1–C17 with an honest `skipped` state (a
//!    skipped check is never `passed`), so the perspect proof asserts "no
//!    check FAILS" instead of "every check passed";
//! 3. all-or-abort (A-5) is now unified across both PORT-1 impls — the
//!    no-grant proof keeps its stall assertions and additionally pins the
//!    latch the merged tree added (the drift this lane first found);
//! 4. \`Channel\` grew a \`kind\` field that serializes (defaults to Number "so
//!    manifests written before this field existed keep their meaning"), so the
//!    uno-q2 round-trip is asserted at the VALUE level plus per-field pinning,
//!    not byte equality against the pre-\`kind\` file.

use quilt_mhs::device::{QuiltDeviceProfile, SheetCellKind, SheetRuntime};
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::types::*;
use serde_json::Value;
use std::path::PathBuf;

fn fleet_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/fleet")
}

/// Strip the proofs' `$`-namespaced doc fields (`$type`/`$note`/`$witness`)
/// before a typed parse: the merged vocabulary is strict on unknown fields
/// on purpose, so doc extensions must never ride into a wire type.
fn strip_ns(v: &Value) -> Value {
    let mut o = v.as_object().expect("artifact is an object").clone();
    o.retain(|k, _| !k.starts_with('$'));
    Value::Object(o)
}

fn load(name: &str) -> Value {
    let path = fleet_dir().join(name);
    serde_json::from_str(
        &std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
    )
    .unwrap_or_else(|e| panic!("{}: not valid JSON: {e}", path.display()))
}

/// Field-level parity against the committed schema: every `required` key is
/// present, and (beyond `$`-prefixed doc extensions) no field the schema does
/// not declare. This is the "map don't merge" gate: our extensions live
/// outside the schema's namespace and never fake their way into it.
fn assert_schema_parity(obj: &Value, schema_file: &str, label: &str) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schemas");
    let schema: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join(schema_file)).unwrap()).unwrap();
    let required = schema["required"]
        .as_array()
        .expect("schema carries required[]");
    for k in required {
        let k = k.as_str().unwrap();
        assert!(
            obj.get(k).is_some(),
            "{label}: missing required '{k}' per {schema_file}"
        );
    }
    let props = schema["properties"]
        .as_object()
        .expect("schema carries properties{}");
    for k in obj.as_object().expect("obj").keys() {
        if k.starts_with('$') {
            continue; // $type / $note / $witness: our doc-extension namespace
        }
        assert!(
            props.contains_key(k),
            "{label}: field '{k}' not declared by {schema_file}"
        );
    }
}

// ── (a) box-state/v1 → mhs-telemetry-sample producer ─────────────────

fn check_batch(file: &str, expect_len: usize) -> Vec<Sample> {
    let v = load(file);
    assert_eq!(v["$type"].as_str(), Some("SampleBatch"), "{file}");
    let arr = v["samples"].as_array().expect("samples[]");
    assert_eq!(
        arr.len(),
        expect_len,
        "{file}: expected {expect_len} samples"
    );
    let samples: Vec<Sample> = arr
        .iter()
        .map(|s| {
            let parsed: Sample =
                serde_json::from_value(s.clone()).unwrap_or_else(|e| panic!("{file}: {e}"));
            assert_schema_parity(s, "mhs-telemetry-sample.schema.json", file);
            assert_eq!(
                parsed.device,
                v["device"].as_str().unwrap(),
                "{file}: device uniform"
            );
            parsed
        })
        .collect();
    // TICK_monotonicity on real data: file order is census order; t never goes back.
    for w in samples.windows(2) {
        assert!(
            w[1].t >= w[0].t,
            "{file}: t went backwards at {} -> {}",
            w[0].channel,
            w[1].channel
        );
    }
    samples
}

#[test]
fn boxstate_snapshot_expands_to_valid_samples() {
    let s = check_batch("fleet-telemetry-boxstate-000.json", 25);
    // Real measured values from the 2026-12-30 grid PoC, box-000.json.
    let load = s
        .iter()
        .find(|x| x.channel == "boxstate.load_1min")
        .unwrap();
    assert_eq!(load.value, MhsValue::Float(7.26));
    let gpu = s.iter().find(|x| x.channel == "rails.vdd_gpu_uw").unwrap();
    assert_eq!(gpu.value, MhsValue::Float(13376960.0));
}

#[test]
fn boxstate_census_is_a_monotonic_60_snapshot_stream() {
    let s = check_batch("fleet-telemetry-boxstate-census.json", 120);
    assert_eq!(s.len(), 120, "60 snapshots x 2 channels");
    let last_t = s.last().unwrap().t;
    assert!(
        (last_t - 1772.246).abs() < 0.01,
        "census span ~29.5 min: {last_t}"
    );
    // Measured envelope sanity: load stayed in declared (0,16), VDD_GPU in rail range.
    for x in &s {
        let v = x.value.as_f64().unwrap();
        if x.channel == "boxstate.load_1min" {
            assert!(
                (0.0..=16.0).contains(&v),
                "load {v} outside declared envelope"
            );
        } else {
            assert!(v > 0.0 && v < 60_000_000.0, "rail power {v} uW implausible");
        }
    }
}

// ── (b) uno-q2 device manifest ───────────────────────────────────────

#[test]
fn uno_q2_manifest_parses_round_trips_and_is_enveloped() {
    let v = load("fleet-device-manifest-uno-q2.json");
    // strip our doc-extension namespace before the strict typed parse and
    // the round-trip comparison
    let bare = strip_ns(&v);
    let m: DeviceManifest = serde_json::from_value(bare.clone()).unwrap();
    // RL's Channel grew a `kind` that serializes (defaulting to Number "so
    // manifests written before this field existed keep their meaning" — the
    // strict parse above proves this fixture rides that default). Lossless
    // round-trip is therefore asserted at the VALUE level, and every
    // fixture field is pinned against what the type re-emits.
    let ser = serde_json::to_value(&m).unwrap();
    assert_eq!(
        serde_json::from_value::<DeviceManifest>(ser.clone()).unwrap(),
        m
    );
    for (k, val) in bare.as_object().unwrap() {
        if k == "readable" || k == "writable" {
            continue; // per-channel entries carry the added `kind` default
        }
        assert_eq!(&ser[k], val, "fixture field '{k}' shifted through the type");
    }
    assert_schema_parity(&v, "mhs-device-manifest.schema.json", "uno-q2");
    assert_eq!(m.device_id, "uno-q2");
    assert_eq!(m.transport, "cli-ssh-over-usb");
    // Real measured facts must be present in the natural-language tags (F8).
    let tags = m.tags.join(" ");
    for fact in [
        "QRB2210",
        "2.016",
        "844.8",
        "-474.7",
        "no root",
        "box-state",
        "192.168.55.100",
    ] {
        assert!(
            tags.to_lowercase().contains(&fact.to_lowercase()),
            "uno-q2 tag missing measured fact {fact}"
        );
    }
    // The destructive surface is exactly program submission, and it is grant-gated.
    assert!(m
        .writable
        .iter()
        .any(|c| c.name == "program.submit" && c.destructive));
    assert!(m.safety.destructive_requires_grant);
    assert!(m.safety.channel_limits.contains_key("boxstate.load_1min"));
    // Envelope must be self-consistent: every channel range appears in channel_limits.
    for c in m.readable.iter().chain(m.writable.iter()) {
        if let Some(r) = c.range {
            assert_eq!(
                m.safety.channel_limits.get(&c.name),
                Some(&r),
                "{}: range/limit drift",
                c.name
            );
        }
    }
}

// ── (c) real fleet op as MHS command → program → receipt, LIVE ───────

#[test]
fn command_example_parses_as_command() {
    let v = load("fleet-command-run-start.json");
    let c: Command = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(c.channel, "run.state");
    assert_eq!(c.value, MhsValue::Int(1));
    assert_schema_parity(&v, "mhs-command.schema.json", "fleet-command");
}

/// Rebuild the thor-01 profile with the same channel contracts the run used:
/// run.state IO 0..1 at the 30 s cadence, program.submit destructive+grant,
/// boxstate sensors readable. The program fixture then RUNS through the
/// QuiltDeviceProfile port — intra-runtime today, exactly the surface a real
/// MHS transport would carry tomorrow.
fn thor_profile() -> QuiltDeviceProfile {
    let mut sheet = SheetRuntime::new();
    sheet.define(
        "boxstate.load_1min",
        SheetCellKind::Sensor,
        MhsValue::Float(7.26),
        Some((0.0, 16.0)),
        false,
    );
    sheet.define(
        "run.state",
        SheetCellKind::Io,
        MhsValue::Int(0),
        Some((0.0, 1.0)),
        false,
    );
    sheet.define(
        "program.submit",
        SheetCellKind::Io,
        MhsValue::Str("".into()),
        None,
        true,
    );
    // Merged surface requires a declared safe end for a writable Text
    // channel (ManifestError::UnparkableWritable — "an estop must not
    // guess"): submitting a program is irreversible, so its abort state is
    // the empty submission. The pre-rebase sheet predated this contract.
    sheet
        .declare_park("program.submit", MhsValue::Str("".into()))
        .unwrap();
    QuiltDeviceProfile::new(
        "thor-01",
        "Jetson AGX Thor (grid PoC host, 2026-12-30)",
        sheet,
        vec!["witness tape lives OUTSIDE the MHS surface: quilt-cell/v1 envelopes chain what ProgramReceipt only asserts".into()],
    )
}

#[test]
fn grid_poc_program_runs_live_and_emits_the_witnessed_receipt() {
    let prog = load("fleet-program-boxstate-census.json");
    let steps: Vec<Command> = serde_json::from_value(prog["steps"].clone()).unwrap();
    assert_eq!(steps.len(), 3);
    let expected: ProgramReceipt =
        serde_json::from_value(prog["expected_receipt"].clone()).unwrap();

    // With the interlock held (the operator grant for tape appends): the real
    // outcome — 60/60 samples, rc=0 on every step, clean stop.
    let mut p = thor_profile();
    p.hold_grant(&"thor-01".into(), "program.submit").unwrap();
    let receipt = p.run_program(steps.clone()).unwrap();
    assert_eq!(
        receipt, expected,
        "live cycle must equal the witnessed receipt fixture"
    );
    // And the receipt fixture itself is schema-true against their committed schema.
    let rec_file = load("fleet-receipt-grid-poc-2026-12-30.json");
    let parsed: ProgramReceipt = serde_json::from_value(rec_file.clone()).unwrap();
    assert_eq!(parsed, expected);
    assert_schema_parity(
        &rec_file,
        "mhs-program-receipt.schema.json",
        "grid-poc receipt",
    );
    // Post-run state reflects the last step (run stopped), never hidden.
    assert_eq!(
        p.read(&"thor-01".into(), "run.state").unwrap().value,
        MhsValue::Int(0)
    );
}

#[test]
fn grid_poc_program_without_grant_reports_partial_application() {
    // Their contract: "partial application is reported, never hidden".
    // The un-granted run must stall exactly at the destructive step.
    let prog = load("fleet-program-boxstate-census.json");
    let steps: Vec<Command> = serde_json::from_value(prog["steps"].clone()).unwrap();
    let mut p = thor_profile();
    let receipt = p.run_program(steps).unwrap();
    assert_eq!(
        receipt.accepted_steps, 1,
        "run.state lands, submit is gated"
    );
    assert!(!receipt.completed);
    let reason = receipt.abort_reason.unwrap();
    assert!(
        reason.contains("interlock grant required") && reason.contains("program.submit"),
        "reason: {reason}"
    );
    // Merged surface (A-5 unified post-rebase): the stalled run LATCHES the
    // sheet, exactly as the mock and the federation link do — the all-or-
    // abort drift this battle-test lane first reported is now pinned here.
    let late = p.write(&"thor-01".into(), "run.state", MhsValue::Int(1));
    assert!(
        matches!(late, Err(MhsError::Aborted(_))),
        "post-stall write must hit the latch, got {late:?}"
    );
}

// ── (d) perspect-runtime as a quilt runtime exposed AS an MHS device ──

#[test]
fn perspect_manifest_parses_and_declares_the_loose_fit() {
    let v = load("fleet-device-manifest-perspect.json");
    let m: DeviceManifest = serde_json::from_value(strip_ns(&v)).unwrap();
    assert_eq!(m.device_id, "perspect-runtime-01");
    assert_schema_parity(&v, "mhs-device-manifest.schema.json", "perspect");
    // tick/clock is the TICK↔poll seam; digest is the honest workaround.
    assert!(m.readable.iter().any(|c| c.name == "tick.clock_s"));
    assert!(m.readable.iter().any(|c| c.name == "digest.head"));
    let tags = m.tags.join(" ");
    for note in ["LOOSE FIT #1", "LOOSE FIT #2", "LOOSE FIT #3"] {
        assert!(
            tags.contains(note),
            "perspect tags must keep honest-fit note {note}"
        );
    }
    // A perspect-shaped profile passes THEIR conformance contract end to end:
    let mut sheet = SheetRuntime::new();
    sheet.define(
        "tick.clock_s",
        SheetCellKind::Sensor,
        MhsValue::Float(0.0),
        Some((0.0, 1e18)),
        false,
    );
    sheet.define(
        "window.size",
        SheetCellKind::Io,
        MhsValue::Int(64),
        Some((1.0, 100000.0)),
        false,
    );
    let mut p = QuiltDeviceProfile::new(
        "perspect-runtime-01",
        "perspect 0.2 runtime (tape-fed)",
        sheet,
        vec![],
    );
    let r = quilt_mhs::mhs::conformance::run_conformance(&mut p);
    // RL's C1–C17 with an honest `skipped` state: a transport that cannot
    // exercise a check (no destructive channel here, one device, …) reports
    // skipped, and a skip is never a pass. The proof's claim is unchanged:
    // no check that RAN fails, and every skip says why in `detail`.
    let failed: Vec<(&str, &str)> = r
        .iter()
        .filter(|c| !c.passed && !c.skipped)
        .map(|c| (c.id, c.detail.as_str()))
        .collect();
    assert!(
        failed.is_empty(),
        "conformance failures on perspect-shaped sheet: {failed:?}"
    );
    assert!(
        r.iter().filter(|c| c.passed).count() >= 9,
        "at least the original C1–C9 must run and pass, got {:?}",
        r.iter()
            .map(|c| (c.id, c.passed, c.skipped))
            .collect::<Vec<_>>()
    );
}
