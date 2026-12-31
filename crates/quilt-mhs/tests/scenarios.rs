//! The scenario runner against the cookbook. Every `examples/*.json` that
//! is a scenario (`$type == "Scenario"`) must load, run on the transport it
//! names and pass — an example that cannot be run is a lie, and this is
//! the test that keeps the eight of them true. The rest pins the runner's
//! own rules: the first failing step stops the run and every later step is
//! reported as not run; an `{"error": kind}` expectation inverts a step; a
//! malformed file is an error, never a panic; the two transports are what
//! they claim to be.

use quilt_mhs::mhs::scenario::{self, ErrorKind, Scenario, Transport};
use quilt_mhs::mhs::types::{MhsError, MhsResult};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The cookbook, by file stem. A scenario in `examples/` that is not in
/// this list, or a name in it with no passing file, fails the test.
const COOKBOOK: [&str; 8] = [
    "abort_recovery",
    "cli_session",
    "code_file",
    "incubator_loop",
    "laser_lock",
    "mcp_tool_use",
    "microscope_scan",
    "plate_transfer",
];

fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

fn read_json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn parse(json: &str) -> MhsResult<Scenario> {
    serde_json::from_str(json).map_err(MhsError::from)
}

fn run_json(json: &str) -> scenario::ScenarioReport {
    let s = parse(json).unwrap_or_else(|e| panic!("scenario does not parse: {e}"));
    let mut adapter = scenario::adapter_for(s.transport).unwrap();
    scenario::run(&mut adapter, &s)
}

// ──────────────────────────────────────────────────────────────────────
// 1. The cookbook runs
// ──────────────────────────────────────────────────────────────────────

#[test]
fn every_example_scenario_loads_and_passes() {
    let mut ran: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(examples_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let v = read_json(&path);
        if !scenario::is_scenario(&v) {
            continue;
        }
        let loaded = scenario::load(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(
            !loaded.description.trim().is_empty(),
            "{}: a scenario says what it shows",
            path.display()
        );
        assert!(
            !loaded.steps.is_empty(),
            "{}: a scenario has steps",
            path.display()
        );
        let report =
            scenario::run_file(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(report.passed, "{}\n{report}", path.display());
        assert_eq!(
            report.steps.len(),
            loaded.steps.len(),
            "{}: one report line per step",
            path.display()
        );
        assert!(report.steps.iter().all(|s| s.passed), "{report}");
        ran.push(
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap()
                .to_string(),
        );
    }
    ran.sort();
    assert_eq!(ran, COOKBOOK, "the cookbook is exactly these eight files");
}

#[test]
fn the_cookbook_uses_both_transports_and_the_negative_expectations() {
    let mut transports = Vec::new();
    let mut error_expects: Vec<String> = Vec::new();
    for name in COOKBOOK {
        let path = examples_dir().join(format!("{name}.json"));
        let s = scenario::load(&path).unwrap();
        transports.push((name, s.transport));
        for step in &s.steps {
            if let quilt_mhs::mhs::scenario::Step::Effect {
                expect: Some(e), ..
            }
            | quilt_mhs::mhs::scenario::Step::View {
                expect: Some(e), ..
            } = step
            {
                if let quilt_mhs::mhs::scenario::Expect::Error(kind) = e {
                    error_expects.push(kind.to_string());
                }
            }
        }
    }
    assert!(transports.contains(&("abort_recovery", Transport::QuiltDemo)));
    assert_eq!(
        transports
            .iter()
            .filter(|(_, t)| *t == Transport::Mock)
            .count(),
        7,
        "seven scenarios run on the mock lab"
    );
    // The brief asked for both of these somewhere in the cookbook.
    assert!(
        error_expects.contains(&"safety_violation".to_string()),
        "{error_expects:?}"
    );
    assert!(
        error_expects.contains(&"grant_required".to_string()),
        "{error_expects:?}"
    );
    assert!(
        error_expects.contains(&"aborted".to_string()),
        "{error_expects:?}"
    );
}

// ──────────────────────────────────────────────────────────────────────
// 2. First failure stops the run
// ──────────────────────────────────────────────────────────────────────

#[test]
fn an_unmet_view_expectation_fails_at_that_step_and_later_steps_are_not_run() {
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "too hot to be true",
          "steps": [
            { "op": "bind_device", "cell": "temp", "device": "mock-thermal-01", "channel": "bath.temperature" },
            { "op": "view", "cell": "temp", "expect": { "gte": 99.0 } },
            { "op": "tick", "dt": 1.0 }
          ]
        }"#,
    );
    assert!(!report.passed, "{report}");
    assert_eq!(report.failed_at(), Some(1));
    assert!(report.steps[0].passed);
    assert_eq!(report.steps[1].index, 1);
    assert_eq!(report.steps[1].op, "view");
    assert!(!report.steps[1].passed);
    assert!(
        report.steps[1].detail.contains("expected >= 99, got 22"),
        "{}",
        report.steps[1].detail
    );
    assert_eq!(report.steps[2].index, 2);
    assert_eq!(report.steps[2].op, "tick");
    assert!(!report.steps[2].passed);
    assert_eq!(report.steps[2].detail, "not run (stopped at step 1)");
    let text = report.to_string();
    let last = text.lines().last().unwrap();
    assert!(
        last.starts_with("FAIL at step 1 (view): expected >= 99, got 22"),
        "{last}"
    );
}

#[test]
fn a_refused_first_step_leaves_every_later_step_not_run() {
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "no such device",
          "steps": [
            { "op": "bind_device", "cell": "x", "device": "mock-nope-01", "channel": "bath.setpoint" },
            { "op": "view", "cell": "x" }
          ]
        }"#,
    );
    assert!(!report.passed);
    assert_eq!(report.failed_at(), Some(0));
    assert!(
        report.steps[0]
            .detail
            .starts_with("unknown: unknown device or channel: mock-nope-01"),
        "{}",
        report.steps[0].detail
    );
    assert_eq!(report.steps[1].detail, "not run (stopped at step 0)");
}

#[test]
fn an_empty_scenario_does_not_pass() {
    let report = run_json(r#"{"$type": "Scenario", "name": "nothing", "steps": []}"#);
    assert!(!report.passed);
    assert_eq!(report.failed_at(), None);
    assert_eq!(
        report.to_string().lines().last().unwrap(),
        "FAIL: the scenario has no steps"
    );
}

// ──────────────────────────────────────────────────────────────────────
// 3. Expectations
// ──────────────────────────────────────────────────────────────────────

fn gripper(expect: &str) -> String {
    format!(
        r#"{{
          "$type": "Scenario", "name": "ungranted close",
          "steps": [
            {{ "op": "bind_device", "cell": "grip", "device": "mock-arm-01", "channel": "gripper.cmd" }},
            {{ "op": "effect", "cell": "grip", "value": 1.0{expect} }}
          ]
        }}"#
    )
}

#[test]
fn an_error_expectation_passes_only_when_the_step_fails_that_way() {
    // With the expectation: the refusal is the point, and the step passes.
    let expected = run_json(&gripper(r#", "expect": {"error": "grant_required"}"#));
    assert!(expected.passed, "{expected}");
    assert!(expected.steps[1].passed);
    assert!(
        expected.steps[1]
            .detail
            .starts_with("refused as expected (grant_required): interlock grant required: mock-arm-01:gripper.cmd is destructive"),
        "{}",
        expected.steps[1].detail
    );

    // The same step without the expectation fails the scenario, and the
    // report names the kind.
    let bare = run_json(&gripper(""));
    assert!(!bare.passed, "{bare}");
    assert_eq!(bare.failed_at(), Some(1));
    assert!(
        bare.steps[1].detail.starts_with(
            "grant_required: interlock grant required: mock-arm-01:gripper.cmd is destructive"
        ),
        "{}",
        bare.steps[1].detail
    );

    // The wrong kind is a failure too.
    let wrong = run_json(&gripper(r#", "expect": {"error": "safety_violation"}"#));
    assert!(!wrong.passed, "{wrong}");
    assert!(
        wrong.steps[1].detail.starts_with(
            "expected the step to fail with safety_violation, but it failed with grant_required: interlock grant required"
        ),
        "{}",
        wrong.steps[1].detail
    );

    // Expecting a refusal on a step that succeeds is a failure.
    let succeeds = run_json(
        r#"{
          "$type": "Scenario", "name": "a plain write does not fail",
          "steps": [
            { "op": "bind_device", "cell": "pump", "device": "mock-thermal-01", "channel": "pump.duty" },
            { "op": "effect", "cell": "pump", "value": 50.0, "expect": {"error": "safety_violation"} }
          ]
        }"#,
    );
    assert!(!succeeds.passed, "{succeeds}");
    assert!(
        succeeds.steps[1]
            .detail
            .starts_with("expected the step to fail with safety_violation, but it succeeded and produced Float(50.0): pump = 50.0 → mock-thermal-01:pump.duty"),
        "{}",
        succeeds.steps[1].detail
    );
}

#[test]
fn the_safety_violation_expectation_matches_an_out_of_range_write() {
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "250 degrees is not a joint angle",
          "steps": [
            { "op": "bind_device", "cell": "joint", "device": "mock-arm-01", "channel": "joint1.target" },
            { "op": "effect", "cell": "joint", "value": 250.0, "expect": {"error": "safety_violation"} }
          ]
        }"#,
    );
    assert!(report.passed, "{report}");
    assert!(
        report.steps[1]
            .detail
            .contains("outside declared range (-90.0, 90.0)"),
        "{}",
        report.steps[1].detail
    );
}

#[test]
fn eq_keeps_the_spelling_and_near_does_not_care() {
    // 37 is Int(37); 37.0 is Float(37.0); they are not equal.
    let eq_float = run_json(
        r#"{
          "$type": "Scenario", "name": "int written, float expected",
          "steps": [
            { "op": "bind", "cell": "n", "value": 37 },
            { "op": "view", "cell": "n", "expect": {"eq": 37.0} }
          ]
        }"#,
    );
    assert!(!eq_float.passed, "{eq_float}");
    assert!(
        eq_float.steps[1]
            .detail
            .contains("the spelling is kept, Float(37.0) is not Int(37)"),
        "{}",
        eq_float.steps[1].detail
    );
    let eq_int = run_json(
        r#"{
          "$type": "Scenario", "name": "int written, int expected",
          "steps": [
            { "op": "bind", "cell": "n", "value": 37 },
            { "op": "view", "cell": "n", "expect": {"eq": 37} },
            { "op": "view", "cell": "n", "expect": {"near": [36.9, 0.2]} }
          ]
        }"#,
    );
    assert!(eq_int.passed, "{eq_int}");
    // eq works on the non-numeric kinds, where there is no spelling to keep.
    let eq_kinds = run_json(
        r#"{
          "$type": "Scenario", "name": "booleans, strings, null",
          "steps": [
            { "op": "bind", "cell": "b", "value": true },
            { "op": "view", "cell": "b", "expect": {"eq": true} },
            { "op": "bind", "cell": "s", "value": "A1" },
            { "op": "view", "cell": "s", "expect": {"eq": "A1"} },
            { "op": "link", "from": "s", "to": "nul" },
            { "op": "view", "cell": "nul", "expect": {"eq": null} }
          ]
        }"#,
    );
    assert!(eq_kinds.passed, "{eq_kinds}");
}

#[test]
fn a_non_numeric_actual_is_unmet_for_near_gte_and_lte() {
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "hot is not a number",
          "steps": [
            { "op": "bind", "cell": "t", "value": "hot" },
            { "op": "view", "cell": "t", "expect": {"near": [1.0, 0.5]} }
          ]
        }"#,
    );
    assert!(!report.passed, "{report}");
    assert_eq!(report.failed_at(), Some(1));
    assert!(
        report.steps[1]
            .detail
            .contains("expected 1 ± 0.5, got \"hot\" which is not a number"),
        "{}",
        report.steps[1].detail
    );
    for expect in [r#"{"gte": 0.0}"#, r#"{"lte": 0.0}"#] {
        let json = format!(
            r#"{{
              "$type": "Scenario", "name": "still not a number",
              "steps": [
                {{ "op": "bind", "cell": "b", "value": true }},
                {{ "op": "view", "cell": "b", "expect": {expect} }}
              ]
            }}"#
        );
        let report = run_json(&json);
        assert!(!report.passed, "{report}");
        assert!(
            report.steps[1].detail.contains("which is not a number"),
            "{}",
            report.steps[1].detail
        );
    }
}

#[test]
fn program_expect_completed_is_checked_against_the_receipt() {
    // A program with an out-of-range second step: one accepted, latched.
    let refused = r#"[{"device": "mock-arm-01", "channel": "joint1.target", "value": 30.0},
                      {"device": "mock-arm-01", "channel": "gripper.cmd", "value": 1.5}]"#;
    let expects_false = run_json(&format!(
        r#"{{"$type": "Scenario", "name": "refused", "steps": [{{ "op": "program", "expect_completed": false, "steps": {refused} }}]}}"#
    ));
    assert!(expects_false.passed, "{expects_false}");
    assert!(
        expects_false.steps[0].detail.starts_with(
            "1/2 steps accepted, aborted: safety violation on mock-arm-01:gripper.cmd"
        ),
        "{}",
        expects_false.steps[0].detail
    );
    let expects_true = run_json(&format!(
        r#"{{"$type": "Scenario", "name": "refused but expected to complete", "steps": [{{ "op": "program", "expect_completed": true, "steps": {refused} }}]}}"#
    ));
    assert!(!expects_true.passed, "{expects_true}");
    assert!(
        expects_true.steps[0]
            .detail
            .starts_with("expected completed = true, got completed = false: 1/2 steps accepted"),
        "{}",
        expects_true.steps[0].detail
    );
    // Without expect_completed a refused program is not a failure: the
    // receipt says what happened.
    let bare = run_json(&format!(
        r#"{{"$type": "Scenario", "name": "refused, no expectation", "steps": [{{ "op": "program", "steps": {refused} }}]}}"#
    ));
    assert!(bare.passed, "{bare}");
    assert!(
        bare.steps[0]
            .detail
            .starts_with("1/2 steps accepted, aborted"),
        "{}",
        bare.steps[0].detail
    );
}

#[test]
fn a_program_value_that_is_not_an_mhs_value_fails_the_step_with_bad_value() {
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "arrays are not values",
          "steps": [
            { "op": "program", "steps": [{"device": "mock-arm-01", "channel": "joint1.target", "value": [1, 2]}] }
          ]
        }"#,
    );
    assert!(!report.passed, "{report}");
    assert!(
        report.steps[0]
            .detail
            .starts_with("bad_value: bad value: arrays are not MHS values (2 elements)"),
        "{}",
        report.steps[0].detail
    );
}

#[test]
fn a_tick_that_does_not_advance_is_not_monotonic() {
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "time stands still",
          "steps": [ { "op": "tick", "dt": 0.0 } ]
        }"#,
    );
    assert!(!report.passed);
    assert_eq!(report.steps[0].detail, "not_monotonic: clock only advances");
}

// ──────────────────────────────────────────────────────────────────────
// 4. Malformed files
// ──────────────────────────────────────────────────────────────────────

#[test]
fn malformed_files_are_clear_errors_not_panics() {
    let cases: [(&str, &str, &str); 12] = [
        ("wrong $type", r#"{"$type": "Program", "name": "x", "steps": []}"#, "unknown variant `Program`, expected `Scenario`"),
        ("missing $type", r#"{"name": "x", "steps": []}"#, "missing field `$type`"),
        ("unknown op", r#"{"$type": "Scenario", "name": "x", "steps": [{"op": "frobnicate", "cell": "c"}]}"#, "unknown variant `frobnicate`, expected one of `bind`, `bind_device`, `link`, `grant`, `effect`, `view`, `tick`, `program`, `disturb`, `abort`, `forget`"),
        ("unknown step field", r#"{"$type": "Scenario", "name": "x", "steps": [{"op": "tick", "dt": 1.0, "colour": "red"}]}"#, "unknown field `colour`"),
        ("unknown scenario field", r#"{"$type": "Scenario", "name": "x", "steps": [], "steps2": []}"#, "unknown field `steps2`"),
        ("unknown transport", r#"{"$type": "Scenario", "name": "x", "transport": "carrier-pigeon", "steps": []}"#, "unknown variant `carrier-pigeon`, expected `mock` or `quilt_demo`"),
        ("missing name", r#"{"$type": "Scenario", "steps": []}"#, "missing field `name`"),
        ("empty expectation", r#"{"$type": "Scenario", "name": "x", "steps": [{"op": "view", "cell": "c", "expect": {}}]}"#, "an expectation needs exactly one key"),
        ("two keys in an expectation", r#"{"$type": "Scenario", "name": "x", "steps": [{"op": "view", "cell": "c", "expect": {"eq": 1, "gte": 0}}]}"#, "an expectation takes exactly one key, found `gte` as a second one"),
        ("unknown expectation", r#"{"$type": "Scenario", "name": "x", "steps": [{"op": "view", "cell": "c", "expect": {"about": 1}}]}"#, "unknown field `about`, expected one of `eq`, `near`, `gte`, `lte`, `error`"),
        ("near with one number", r#"{"$type": "Scenario", "name": "x", "steps": [{"op": "view", "cell": "c", "expect": {"near": [1.0]}}]}"#, "`near` takes [target, tolerance]"),
        ("unknown error kind", r#"{"$type": "Scenario", "name": "x", "steps": [{"op": "view", "cell": "c", "expect": {"error": "explosion"}}]}"#, "unknown variant `explosion`"),
    ];
    for (what, json, expected) in cases {
        let err = parse(json).expect_err(what);
        let text = err.to_string();
        assert!(text.contains(expected), "{what}: {text}");
        assert!(
            text.starts_with("transport failure: json:"),
            "{what}: {text}"
        );
    }
}

#[test]
fn load_reports_the_path_and_the_problem() {
    let dir = std::env::temp_dir();
    let good = dir.join(format!("quilt-mhs-scenario-{}.json", std::process::id()));
    let bad = dir.join(format!(
        "quilt-mhs-scenario-bad-{}.json",
        std::process::id()
    ));
    let missing = dir.join("quilt-mhs-scenario-does-not-exist.json");
    std::fs::write(
        &good,
        r#"{"$type": "Scenario", "name": "tmp", "steps": [{"op": "tick", "dt": 1.0}]}"#,
    )
    .unwrap();
    std::fs::write(
        &bad,
        r#"{"$type": "Scenario", "name": "tmp", "steps": [{"op": "nope"}]}"#,
    )
    .unwrap();
    let loaded = scenario::load(&good).unwrap();
    assert_eq!(loaded.name, "tmp");
    let err = scenario::load(&bad).unwrap_err().to_string();
    assert!(
        err.contains(&format!("{}: json: unknown variant", bad.display())),
        "{err}"
    );
    let err = scenario::load(&missing).unwrap_err().to_string();
    assert!(
        err.contains(&format!("{}: io:", missing.display())),
        "{err}"
    );
    let report = scenario::run_file(&good).unwrap();
    assert!(report.passed, "{report}");
    std::fs::remove_file(good).unwrap();
    std::fs::remove_file(bad).unwrap();
}

#[test]
fn invalid_json_is_an_error_too() {
    let err = parse("{\"$type\": \"Scenario\", \"name\": ").unwrap_err();
    assert!(err.to_string().contains("json:"), "{err}");
}

// ──────────────────────────────────────────────────────────────────────
// 5. Transports
// ──────────────────────────────────────────────────────────────────────

#[test]
fn quilt_demo_runs_against_the_demo_sheet() {
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "the demo sheet", "transport": "quilt_demo",
          "steps": [
            { "op": "bind_device", "cell": "depth", "device": "quilt-demo", "channel": "bilge.depth" },
            { "op": "bind_device", "cell": "pump", "device": "quilt-demo", "channel": "pump.duty" },
            { "op": "view", "cell": "depth", "expect": {"near": [0.12, 0.0001]} },
            { "op": "effect", "cell": "pump", "value": 60.0, "expect": {"near": [60.0, 0.0001]} },
            { "op": "tick", "dt": 1.0 }
          ]
        }"#,
    );
    assert!(report.passed, "{report}");
}

#[test]
fn a_transport_that_cannot_inject_faults_refuses_a_disturb_step() {
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "no physics on a live sheet", "transport": "quilt_demo",
          "steps": [
            { "op": "disturb", "device": "quilt-demo", "channel": "bilge.depth", "value": 1.5 },
            { "op": "tick", "dt": 1.0 }
          ]
        }"#,
    );
    assert!(!report.passed, "{report}");
    assert_eq!(report.failed_at(), Some(0));
    assert!(
        report.steps[0].detail.starts_with(
            "transport: transport failure: fault injection is not supported on this transport; this transport cannot inject faults"
        ),
        "{}",
        report.steps[0].detail
    );
    assert_eq!(report.steps[1].detail, "not run (stopped at step 0)");
}

#[test]
fn a_disturb_on_the_mock_reaches_a_readable_channel() {
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "physics does not ask",
          "steps": [
            { "op": "bind_device", "cell": "temp", "device": "mock-thermal-01", "channel": "bath.temperature" },
            { "op": "disturb", "device": "mock-thermal-01", "channel": "bath.temperature", "value": 150.0 },
            { "op": "view", "cell": "temp", "expect": {"near": [150.0, 0.001]} }
          ]
        }"#,
    );
    assert!(report.passed, "{report}");
    // ... and the same value written as a command is refused: the
    // envelope is consulted for commands and never for physics.
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "commands do ask",
          "steps": [
            { "op": "bind_device", "cell": "set", "device": "mock-thermal-01", "channel": "bath.setpoint" },
            { "op": "effect", "cell": "set", "value": 150.0, "expect": {"error": "safety_violation"} }
          ]
        }"#,
    );
    assert!(report.passed, "{report}");
}

// ──────────────────────────────────────────────────────────────────────
// 6. adapter_for
// ──────────────────────────────────────────────────────────────────────

#[test]
fn adapter_for_builds_the_lab_the_transport_names() {
    let mut mock = scenario::adapter_for(Transport::Mock).unwrap();
    let devices = mock.discover().unwrap();
    assert_eq!(devices.len(), 6, "{devices:?}");
    assert!(devices.contains(&"mock-laser-01".to_string()));

    let mut demo = scenario::adapter_for(Transport::QuiltDemo).unwrap();
    assert_eq!(demo.discover().unwrap(), vec!["quilt-demo".to_string()]);

    // Each call is a fresh lab: nothing carries over between runs.
    let manifest = demo.manifest(&"quilt-demo".to_string()).unwrap();
    manifest.validate().unwrap();
    assert!(manifest
        .writable
        .iter()
        .any(|c| c.name == "engine.scram" && c.destructive));
    let again = scenario::adapter_for(Transport::QuiltDemo).unwrap();
    assert_eq!(again.clock, 0.0);
    assert!(again.journal.is_empty());
}

#[test]
fn mock_is_the_default_transport() {
    let s = parse(r#"{"$type": "Scenario", "name": "x", "steps": [{"op": "tick", "dt": 1.0}]}"#)
        .unwrap();
    assert_eq!(s.transport, Transport::Mock);
    assert_eq!(s.tag, scenario::ScenarioTag::Scenario);
    assert_eq!(s.description, "");
}

// ──────────────────────────────────────────────────────────────────────
// 7. The types themselves
// ──────────────────────────────────────────────────────────────────────

#[test]
fn a_scenario_round_trips_through_json() {
    for name in COOKBOOK {
        let path = examples_dir().join(format!("{name}.json"));
        let text = std::fs::read_to_string(&path).unwrap();
        let s: Scenario = serde_json::from_str(&text).unwrap();
        let json = serde_json::to_string_pretty(&s).unwrap();
        let back: Scenario = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s, "{name}");
        // and the shape an author wrote is the shape serde writes back
        let original: Value = serde_json::from_str(&text).unwrap();
        let written: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(written, original, "{name}");
    }
}

#[test]
fn is_scenario_recognises_the_type_tag() {
    let yes: Value = serde_json::from_str(r#"{"$type": "Scenario"}"#).unwrap();
    let no: Value = serde_json::from_str(r#"{"$type": "Program"}"#).unwrap();
    let untagged: Value = serde_json::from_str(r#"{"name": "x"}"#).unwrap();
    let not_an_object: Value = serde_json::from_str("[1]").unwrap();
    assert!(scenario::is_scenario(&yes));
    assert!(!scenario::is_scenario(&no));
    assert!(!scenario::is_scenario(&untagged));
    assert!(!scenario::is_scenario(&not_an_object));
}

#[test]
fn error_kinds_map_one_to_one_and_print_their_file_names() {
    let cases = [
        (MhsError::Unknown("x".into()), ErrorKind::Unknown, "unknown"),
        (
            MhsError::SafetyViolation("d".into(), "why".into()),
            ErrorKind::SafetyViolation,
            "safety_violation",
        ),
        (
            MhsError::GrantRequired("g".into()),
            ErrorKind::GrantRequired,
            "grant_required",
        ),
        (MhsError::Aborted("a".into()), ErrorKind::Aborted, "aborted"),
        (
            MhsError::BadValue("b".into()),
            ErrorKind::BadValue,
            "bad_value",
        ),
        (
            MhsError::NotMonotonic,
            ErrorKind::NotMonotonic,
            "not_monotonic",
        ),
        (
            MhsError::Transport("t".into()),
            ErrorKind::Transport,
            "transport",
        ),
    ];
    for (err, kind, name) in &cases {
        assert_eq!(&ErrorKind::of(err), kind);
        assert_eq!(kind.to_string(), *name);
        assert_eq!(
            serde_json::to_value(kind).unwrap(),
            Value::String(name.to_string())
        );
        assert_eq!(
            serde_json::from_str::<ErrorKind>(&format!("\"{name}\"")).unwrap(),
            *kind
        );
    }
}

#[test]
fn the_schema_describes_the_file_format() {
    let schema = schemars::schema_for!(Scenario);
    let root: Value = serde_json::to_value(&schema).unwrap();
    let defs = &root["definitions"];
    let required = root["required"].as_array().unwrap();
    for field in ["$type", "name", "steps"] {
        assert!(
            required.contains(&Value::String(field.into())),
            "{field} is required: {required:?}"
        );
    }
    for field in ["description", "transport"] {
        assert!(
            !required.contains(&Value::String(field.into())),
            "{field} is optional"
        );
    }
    assert_eq!(root["additionalProperties"], Value::Bool(false));

    // The discriminator has exactly one value, and the transport two. A
    // documented property carries its `$ref` under `allOf` (the description
    // has to live somewhere), an undocumented one directly.
    let resolve = |schema: &Value| -> &Value {
        let reference = schema["$ref"]
            .as_str()
            .or_else(|| schema["allOf"][0]["$ref"].as_str())
            .unwrap();
        &defs[reference.trim_start_matches("#/definitions/")]
    };
    let tag = resolve(&root["properties"]["$type"]);
    assert_eq!(tag["oneOf"][0]["enum"], serde_json::json!(["Scenario"]));
    assert_eq!(tag["oneOf"].as_array().unwrap().len(), 1);
    let transports: Vec<&str> = resolve(&root["properties"]["transport"])["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["enum"][0].as_str().unwrap())
        .collect();
    assert_eq!(transports, ["mock", "quilt_demo"]);

    // Every op is a variant whose only extra keys are its own fields.
    let steps = &defs["Step"]["oneOf"];
    let ops: Vec<&str> = steps
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["properties"]["op"]["enum"][0].as_str().unwrap())
        .collect();
    assert_eq!(
        ops,
        [
            "bind",
            "bind_device",
            "link",
            "grant",
            "effect",
            "view",
            "tick",
            "program",
            "disturb",
            "abort",
            "forget"
        ]
    );
    for variant in steps.as_array().unwrap() {
        assert_eq!(variant["additionalProperties"], Value::Bool(false));
        assert!(variant["required"]
            .as_array()
            .unwrap()
            .contains(&Value::String("op".into())));
    }

    // An expectation: exactly one of five keys, `near` two numbers.
    let expect = &defs["Expect"];
    let keys: Vec<&str> = expect["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["eq", "error", "gte", "lte", "near"]);
    assert_eq!(expect["minProperties"], 1);
    assert_eq!(expect["maxProperties"], 1);
    assert_eq!(expect["additionalProperties"], Value::Bool(false));
    assert_eq!(expect["properties"]["near"]["minItems"], 2);
    assert_eq!(expect["properties"]["near"]["maxItems"], 2);

    // A program step is device + channel + natural-JSON value, with no
    // tagged wire shape anywhere.
    let program = &defs["ProgramStep"]["properties"];
    // any JSON value: no type constraint, no tagged wire shape
    assert!(program["value"].get("type").is_none(), "{program:?}");
    assert!(program["value"].get("oneOf").is_none(), "{program:?}");
    assert!(program["value"].get("anyOf").is_none(), "{program:?}");
    assert_eq!(
        defs["ProgramStep"]["required"],
        serde_json::json!(["channel", "device", "value"])
    );

    // Every cookbook file has the shape the schema describes: every step
    // carries a known op and only its own keys, every expectation one key.
    let fields_of: std::collections::BTreeMap<&str, Vec<&str>> = steps
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            let op = v["properties"]["op"]["enum"][0].as_str().unwrap();
            let mut fields: Vec<&str> = v["properties"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            fields.sort_unstable();
            (op, fields)
        })
        .collect();
    for name in COOKBOOK {
        let v = read_json(&examples_dir().join(format!("{name}.json")));
        assert_eq!(v["$type"], Value::String("Scenario".into()));
        for key in v.as_object().unwrap().keys() {
            assert!(
                ["$type", "description", "name", "steps", "transport"].contains(&key.as_str()),
                "{name}: unknown scenario field {key}"
            );
        }
        for step in v["steps"].as_array().unwrap() {
            let op = step["op"].as_str().unwrap();
            let known = fields_of
                .get(op)
                .unwrap_or_else(|| panic!("{name}: unknown op {op}"));
            for key in step.as_object().unwrap().keys() {
                assert!(
                    known.contains(&key.as_str()),
                    "{name}: {op} has unknown field {key}"
                );
            }
            if let Some(expect) = step.get("expect") {
                assert_eq!(
                    expect.as_object().unwrap().len(),
                    1,
                    "{name}: {op} expect {expect}"
                );
            }
        }
    }

    // and every public type in the module has a schema
    for json in [
        schemars::schema_for!(scenario::Step),
        schemars::schema_for!(scenario::Expect),
        schemars::schema_for!(scenario::ProgramStep),
        schemars::schema_for!(scenario::ErrorKind),
        schemars::schema_for!(scenario::Transport),
        schemars::schema_for!(scenario::ScenarioTag),
        schemars::schema_for!(scenario::StepReport),
        schemars::schema_for!(scenario::ScenarioReport),
    ] {
        assert!(!serde_json::to_value(&json).unwrap().is_null());
    }
}

#[test]
fn expect_round_trips_every_shape() {
    for json in [
        r#"{"eq": 37}"#,
        r#"{"eq": true}"#,
        r#"{"eq": null}"#,
        r#"{"near": [37.0, 0.5]}"#,
        r#"{"gte": 1.5}"#,
        r#"{"lte": -2.0}"#,
        r#"{"error": "aborted"}"#,
    ] {
        let e: scenario::Expect = serde_json::from_str(json).unwrap();
        let out = serde_json::to_string(&e).unwrap();
        let shape: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(shape, serde_json::from_str::<Value>(json).unwrap());
    }
}
