//! The `quilt-mhs` binary, driven the way a user drives it: one process
//! per command, JSON on stdout, one JSON object on stderr, and — for
//! `serve` and `--wire` — the wire protocol over real pipes.
//!
//! Every test runs from the repository root, so the paths a reader sees
//! in the help (`examples/devices/thermal-bath.json`) are the paths the
//! tests use.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

/// The binary under test, as cargo built it.
const BIN: &str = env!("CARGO_BIN_EXE_quilt-mhs");

/// The six devices of the mock lab, in discovery order.
const SIX: [&str; 6] = [
    "mock-arm-01",
    "mock-incubator-01",
    "mock-laser-01",
    "mock-microscope-01",
    "mock-plate-handler-01",
    "mock-thermal-01",
];

/// The repository root (`crates/quilt-mhs-cli` is two levels down).
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root exists")
}

/// `quilt-mhs` ready to run from the repository root.
fn quilt_mhs() -> Command {
    let mut command = Command::new(BIN);
    command.current_dir(root());
    command
}

/// Run `quilt-mhs <args...>` to completion.
fn run(args: &[&str]) -> Output {
    quilt_mhs()
        .args(args)
        .output()
        .expect("quilt-mhs could be started")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

/// The one JSON document a command printed.
fn json_out(output: &Output) -> Value {
    serde_json::from_str(stdout(output).trim()).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON document ({e}): {:?}",
            stdout(output)
        )
    })
}

/// The error object a failed command printed on stderr.
fn error_out(output: &Output) -> Value {
    serde_json::from_str(stderr(output).trim()).unwrap_or_else(|e| {
        panic!(
            "stderr is not one JSON error object ({e}): {:?}",
            stderr(output)
        )
    })
}

/// Assert a command failed with `kind` on stderr, nothing on stdout, and
/// exit status 1.
fn refused(output: &Output, kind: &str) {
    assert_eq!(
        output.status.code(),
        Some(1),
        "stderr: {:?}",
        stderr(output)
    );
    assert_eq!(stdout(output), "", "a refused command prints nothing");
    let error = error_out(output);
    assert_eq!(error["error"]["kind"], kind, "{error}");
    assert!(
        error["error"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty()),
        "the error says what happened: {error}"
    );
}

/// A file in the temporary directory that removes itself when the test
/// ends, however it ends.
struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str, text: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("quilt-mhs-cli-{}-{name}", std::process::id()));
        std::fs::write(&path, text).expect("the temporary file can be written");
        TempFile(path)
    }

    fn name(&self) -> &str {
        self.0.to_str().expect("the temporary path is UTF-8")
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `quilt-mhs serve` with its stdin and stdout on pipes, and a helper
/// that writes one request line and reads one response line.
struct Served {
    child: Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
}

impl Served {
    fn spawn(args: &[&str]) -> Self {
        let mut child = quilt_mhs()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("quilt-mhs serve could be started");
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
        Served {
            child,
            stdin,
            stdout,
        }
    }

    /// Send one request line and return the response line as JSON.
    fn round_trip(&mut self, request: &Value) -> Value {
        writeln!(self.stdin, "{request}").expect("the request can be written");
        self.stdin.flush().expect("the request is flushed");
        let mut line = String::new();
        let read = self
            .stdout
            .read_line(&mut line)
            .expect("the response can be read");
        assert!(
            read > 0,
            "the server closed stdout before answering {request}"
        );
        serde_json::from_str(line.trim())
            .unwrap_or_else(|e| panic!("the response is not JSON ({e}): {line:?}"))
    }

    /// Close the input and wait for the server to stop cleanly.
    fn finish(mut self) {
        drop(self.stdin);
        let status = self.child.wait().expect("the server can be waited for");
        assert!(
            status.success(),
            "the server did not stop cleanly: {status}"
        );
    }
}

// 1 ───────────────────────────────────────────────────────────────────

#[test]
fn discover_manifest_and_pretty_printing() {
    let output = run(&["discover"]);
    assert!(output.status.success());
    assert_eq!(
        json_out(&output),
        json!(SIX),
        "the six ids, compact, as one line: {:?}",
        stdout(&output)
    );
    assert_eq!(stdout(&output).lines().count(), 1, "compact is one line");

    let pretty = run(&["--pretty", "discover"]);
    assert!(pretty.status.success());
    assert_eq!(json_out(&pretty), json!(SIX));
    let text = stdout(&pretty);
    assert!(
        text.lines().count() > 1 && text.contains("\n  \"mock-arm-01\""),
        "pretty indents the array: {text:?}"
    );

    let shown = run(&["manifest", "mock-arm-01"]);
    assert!(shown.status.success());
    let manifest = json_out(&shown);
    assert_eq!(manifest["device_id"], "mock-arm-01");
    assert!(stdout(&shown).contains("\"joint1.target\""));
}

// 2 ───────────────────────────────────────────────────────────────────

#[test]
fn read_and_write_a_number_and_refuse_what_is_not_one() {
    let read = run(&["read", "mock-thermal-01", "bath.temperature"]);
    assert!(read.status.success());
    assert_eq!(
        json_out(&read),
        json!({
            "device": "mock-thermal-01", "channel": "bath.temperature", "value": 22.0, "t": 0.0
        })
    );

    let written = run(&["write", "mock-thermal-01", "bath.setpoint", "65"]);
    assert!(written.status.success());
    assert_eq!(json_out(&written)["value"], 65);

    refused(
        &run(&["write", "mock-thermal-01", "bath.setpoint", "150"]),
        "safety_violation",
    );
    refused(
        &run(&["write", "mock-thermal-01", "bath.setpoint", "hot"]),
        "bad_value",
    );
    refused(
        &run(&["write", "mock-thermal-01", "bath.setpoint", "\"hot\""]),
        "bad_value",
    );
}

#[test]
fn a_value_is_json_first_and_a_bare_word_second() {
    // JSON first: a bare word is a string only when it is not JSON.
    refused(
        &run(&["write", "mock-thermal-01", "bath.setpoint", "true"]),
        "bad_value",
    );
    refused(
        &run(&["write", "mock-thermal-01", "bath.setpoint", "null"]),
        "bad_value",
    );
    refused(
        &run(&["write", "mock-thermal-01", "bath.setpoint", "[65]"]),
        "bad_value",
    );
    // A float stays a float and a negative integer is an integer.
    let float = run(&["write", "mock-thermal-01", "bath.setpoint", "65.5"]);
    assert!(float.status.success());
    assert_eq!(json_out(&float)["value"], 65.5);
    let negative = run(&["write", "mock-microscope-01", "stage.x_target", "-1"]);
    assert!(negative.status.success());
    assert_eq!(json_out(&negative)["value"], -1);
}

// 3 ───────────────────────────────────────────────────────────────────

#[test]
fn abort_needs_a_reason_and_latches_the_device() {
    let no_reason = run(&["abort", "mock-arm-01"]);
    assert_eq!(no_reason.status.code(), Some(2), "usage error");
    assert!(stderr(&no_reason).contains("--reason"));

    let blank = run(&["abort", "mock-arm-01", "--reason", "  "]);
    assert_eq!(
        blank.status.code(),
        Some(2),
        "a blank reason is a usage error"
    );

    let abort = run(&["abort", "mock-arm-01", "--reason", "test estop"]);
    assert!(abort.status.success(), "stderr: {:?}", stderr(&abort));
    assert_eq!(
        json_out(&abort),
        json!({"device": "mock-arm-01", "reason": "test estop", "latched": true})
    );

    // The latch is state of the transport, and nothing is remembered
    // between two commands (the lab lives in the process), so "a write
    // after the abort is refused" is observed on one served lab.
    let mut served = Served::spawn(&["serve"]);
    let abort = json!({"id": 1, "method": "abort", "params": {
        "device": "mock-arm-01", "reason": "test estop"}});
    assert_eq!(served.round_trip(&abort)["result"]["latched"], true);
    let write = served.round_trip(&json!({"id": 2, "method": "write", "params": {
        "device": "mock-arm-01", "channel": "joint1.target", "value": 10}}));
    assert_eq!(write["error"]["kind"], "aborted", "{write}");
    served.finish();
}

// 4 ───────────────────────────────────────────────────────────────────

#[test]
fn grant_and_release_print_null_or_refuse_an_unknown_device() {
    let grant = run(&["grant", "mock-arm-01", "gripper.cmd"]);
    assert!(grant.status.success(), "stderr: {:?}", stderr(&grant));
    assert_eq!(json_out(&grant), Value::Null);

    let release = run(&["release", "mock-arm-01", "gripper.cmd"]);
    assert!(release.status.success());
    assert_eq!(json_out(&release), Value::Null);

    refused(&run(&["grant", "no-such-device", "gripper.cmd"]), "unknown");
}

#[test]
fn a_destructive_channel_is_unlocked_by_a_grant_until_it_is_released() {
    // Nothing is remembered between two `quilt-mhs` commands: the lab
    // lives in the process. The grant has to be held in the same
    // transport as the write, so the sequence is driven over the wire
    // protocol to one served lab.
    let mut served = Served::spawn(&["serve"]);
    let write = |id: u64| {
        json!({"id": id, "method": "write", "params": {
            "device": "mock-arm-01", "channel": "gripper.cmd", "value": 1}})
    };
    let refused = served.round_trip(&write(1));
    assert_eq!(refused["error"]["kind"], "grant_required", "{refused}");

    let gripper = json!({"device": "mock-arm-01", "channel": "gripper.cmd"});
    assert_eq!(
        served.round_trip(&json!({"id": 2, "method": "hold_grant", "params": gripper}))["result"],
        Value::Null
    );
    let accepted = served.round_trip(&write(3));
    assert_eq!(accepted["result"]["value"], 1, "{accepted}");

    // A grant does not widen the envelope.
    let too_far = served.round_trip(&json!({"id": 4, "method": "write", "params": {
        "device": "mock-arm-01", "channel": "gripper.cmd", "value": 1.5}}));
    assert_eq!(too_far["error"]["kind"], "safety_violation", "{too_far}");

    assert_eq!(
        served.round_trip(&json!({"id": 5, "method": "release_grant", "params": gripper}))
            ["result"],
        Value::Null
    );
    let refused_again = served.round_trip(&write(6));
    assert_eq!(
        refused_again["error"]["kind"], "grant_required",
        "{refused_again}"
    );
    served.finish();
}

// 5 ───────────────────────────────────────────────────────────────────

#[test]
fn preflight_answers_from_the_manifest_without_writing() {
    let out_of_range = run(&["preflight", "mock-thermal-01", "bath.setpoint", "150"]);
    assert!(
        out_of_range.status.success(),
        "a preflight is never a failure"
    );
    let report = json_out(&out_of_range);
    assert_eq!(report["accepted"], false, "{report}");
    assert_eq!(report["requires_grant"], false);
    let violations = report["violations"]
        .as_array()
        .expect("violations is an array");
    assert!(
        violations
            .iter()
            .any(|v| v.as_str().is_some_and(|v| v.contains("range"))),
        "a violation names the range: {report}"
    );

    let in_range = run(&["preflight", "mock-thermal-01", "bath.setpoint", "65"]);
    assert!(in_range.status.success());
    assert_eq!(
        json_out(&in_range),
        json!({"accepted": true, "violations": [], "requires_grant": false})
    );

    // A destructive channel can be inside its range and still need a grant.
    let gripper = run(&["preflight", "mock-arm-01", "gripper.cmd", "1"]);
    let gripper = json_out(&gripper);
    assert_eq!(gripper["accepted"], true);
    assert_eq!(gripper["requires_grant"], true);

    // And nothing was written.
    let read = run(&["read", "mock-thermal-01", "bath.setpoint"]);
    assert_eq!(json_out(&read)["value"], 22.0);
}

// 6 ───────────────────────────────────────────────────────────────────

#[test]
fn tick_advances_the_clock_and_prints_it() {
    let tick = run(&["tick", "10"]);
    assert!(tick.status.success());
    assert_eq!(json_out(&tick), json!(10.0));
    assert_eq!(stdout(&tick).trim(), "10.0");
}

#[test]
fn a_tick_that_is_not_a_positive_finite_number_is_refused() {
    refused(&run(&["tick", "nan"]), "not_monotonic");
    refused(&run(&["tick", "0"]), "not_monotonic");
    refused(&run(&["tick", "-1"]), "not_monotonic");
    refused(&run(&["tick", "inf"]), "not_monotonic");
}

// 7 ───────────────────────────────────────────────────────────────────

#[test]
fn conformance_passes_against_the_mock_lab() {
    let output = run(&["conformance"]);
    assert!(output.status.success(), "stderr: {:?}", stderr(&output));
    let table = stdout(&output);
    assert!(table.contains("C17"), "{table}");
    assert!(table.contains("0 failed"), "{table}");
    assert!(table.ends_with('\n'), "the table ends with a newline");
}

// 8 ───────────────────────────────────────────────────────────────────

#[test]
fn a_scenario_runs_on_the_transport_its_file_names() {
    let output = run(&["run", "examples/incubator_loop.json"]);
    assert!(output.status.success(), "stderr: {:?}", stderr(&output));
    assert!(stdout(&output).contains("PASS"), "{}", stdout(&output));

    // The transport flags are refused with `run`, not ignored.
    let refused = run(&["--mock", "run", "examples/incubator_loop.json"]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(stderr(&refused).contains("cannot be used with `run`"));

    // A scenario that fails is exit status 1 and says which step.
    let file = TempFile::new(
        "failing.json",
        r#"{"$type":"Scenario","name":"failing","transport":"mock","steps":[
            {"op":"bind_device","cell":"set","device":"mock-thermal-01","channel":"bath.setpoint"},
            {"op":"effect","cell":"set","value":250.0}
        ]}"#,
    );
    let failed = run(&["run", file.name()]);
    assert_eq!(failed.status.code(), Some(1));
    assert!(
        stdout(&failed).contains("FAIL at step 1"),
        "{}",
        stdout(&failed)
    );
}

#[test]
fn devices_come_from_files() {
    let output = run(&["--device", "examples/devices/thermal-bath.json", "discover"]);
    assert!(output.status.success(), "stderr: {:?}", stderr(&output));
    assert_eq!(json_out(&output), json!(["mock-thermal-01"]));

    // The flag after the command, last on the line: it takes every word
    // after it, so the command's own arguments have to come first.
    let read = run(&[
        "read",
        "mock-thermal-01",
        "bath.temperature",
        "--device",
        "examples/devices/thermal-bath.json",
    ]);
    assert!(read.status.success(), "stderr: {:?}", stderr(&read));
    assert_eq!(json_out(&read)["value"], 22.0);

    // Two files are two devices; a file that is not a device spec is refused.
    let both = run(&[
        "--device",
        "examples/devices/thermal-bath.json",
        "examples/devices/laser.json",
        "discover",
    ]);
    assert!(both.status.success());
    assert_eq!(json_out(&both), json!(["mock-laser-01", "mock-thermal-01"]));
    refused(
        &run(&["--device", "examples/incubator_loop.json", "discover"]),
        "transport",
    );
}

// 9 ───────────────────────────────────────────────────────────────────

#[test]
fn serve_speaks_the_wire_protocol_and_gates_fault_injection() {
    let mut served = Served::spawn(&["serve"]);
    let discovered = served.round_trip(&json!({"id": 7, "method": "discover", "params": {}}));
    assert_eq!(discovered["id"], 7);
    assert_eq!(discovered["ok"], true);
    assert_eq!(discovered["result"], json!(SIX));

    let written = served.round_trip(&json!({"id": 8, "method": "write", "params": {
        "device": "mock-thermal-01", "channel": "bath.setpoint", "value": 65}}));
    assert_eq!(written["id"], 8);
    assert_eq!(written["ok"], true);
    assert_eq!(written["result"]["value"], 65);

    // Fault injection is off by default: the server answers `forbidden`.
    let disturb = json!({"id": 9, "method": "disturb", "params": {
        "device": "mock-laser-01", "channel": "lock.state", "value": 2}});
    let refused = served.round_trip(&disturb);
    assert_eq!(refused["id"], 9);
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["error"]["kind"], "forbidden");
    served.finish();

    let mut with_faults = Served::spawn(&["serve", "--allow-faults"]);
    let injected = with_faults.round_trip(&disturb);
    assert_eq!(injected["ok"], true, "{injected}");
    assert_eq!(injected["result"]["value"], 2);
    with_faults.finish();
}

#[test]
fn mcp_speaks_json_rpc_on_stdio_and_offers_no_fault_injection() {
    let mut mcp = Served::spawn(&["mcp"]);
    let listed = mcp.round_trip(&json!({"jsonrpc": "2.0", "id": "l", "method": "tools/list"}));
    assert_eq!(listed["id"], "l");
    let tools: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("tools is an array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("a tool has a name"))
        .collect();
    for expected in [
        "mhs_discover",
        "mhs_manifest",
        "mhs_read",
        "mhs_write",
        "mhs_run_program",
        "mhs_abort",
        "mhs_grant",
        "mhs_release_grant",
        "mhs_preflight",
    ] {
        assert!(
            tools.contains(&expected),
            "{expected} is offered: {tools:?}"
        );
    }
    assert!(
        !tools.iter().any(|tool| tool.contains("disturb")),
        "fault injection is never a tool: {tools:?}"
    );

    let read = mcp.round_trip(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "mhs_read", "arguments": {"device": "mock-thermal-01", "channel": "bath.temperature"}}}));
    assert_eq!(read["id"], 2);
    assert_eq!(read["result"]["isError"], false, "{read}");
    let text = read["result"]["content"][0]["text"]
        .as_str()
        .expect("text content");
    let sample: Value = serde_json::from_str(text).expect("the tool's text is JSON");
    assert_eq!(sample["value"], 22.0);

    // A refusal the device made is a tool result the agent reads, with the
    // same kind the CLI and the wire use.
    let refused = mcp.round_trip(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": "mhs_write", "arguments": {"device": "mock-thermal-01", "channel": "bath.setpoint", "value": 150}}}));
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    let text = refused["result"]["content"][0]["text"]
        .as_str()
        .expect("text content");
    let error: Value = serde_json::from_str(text).expect("the tool's text is JSON");
    assert_eq!(error["kind"], "safety_violation", "{error}");

    let not_a_tool = mcp.round_trip(&json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": {"name": "mhs_disturb", "arguments": {"device": "mock-laser-01", "channel": "lock.state", "value": 2}}}));
    assert!(not_a_tool.get("error").is_some(), "{not_a_tool}");
    mcp.finish();
}

// 10 ──────────────────────────────────────────────────────────────────

#[test]
fn wire_talks_to_a_served_transport() {
    let output = run(&["--wire", BIN, "serve", "discover"]);
    assert!(output.status.success(), "stderr: {:?}", stderr(&output));
    assert_eq!(json_out(&output), json!(SIX));

    // The same command as one string, and the same flags after the command.
    let quoted = run(&["--wire", &format!("{BIN} serve"), "discover"]);
    assert!(quoted.status.success(), "stderr: {:?}", stderr(&quoted));
    assert_eq!(json_out(&quoted), json!(SIX));
    let after = run(&["discover", "--wire", BIN, "serve"]);
    assert!(after.status.success(), "stderr: {:?}", stderr(&after));
    assert_eq!(json_out(&after), json!(SIX));

    // Everything a command does crosses the wire unchanged.
    let written = run(&[
        "--wire",
        BIN,
        "serve",
        "write",
        "mock-thermal-01",
        "bath.setpoint",
        "65",
    ]);
    assert!(written.status.success());
    assert_eq!(json_out(&written)["value"], 65);
    refused(
        &run(&[
            "--wire",
            BIN,
            "serve",
            "write",
            "mock-thermal-01",
            "bath.setpoint",
            "150",
        ]),
        "safety_violation",
    );

    // A server that cannot be started is a transport failure, named.
    let missing = run(&["--wire", "no-such-mhs-server-xyz", "discover"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("cannot start `no-such-mhs-server-xyz`"));
}

// 11 ──────────────────────────────────────────────────────────────────

#[test]
fn python_client_drives_a_served_lab() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("python3 is not on PATH: skipping examples/python/mhs.py (the wire-protocol reference client)");
        return;
    }
    let output = Command::new("python3")
        .arg(root().join("examples/python/mhs.py"))
        .arg("--serve-command")
        .arg(BIN)
        .arg("serve")
        .current_dir(root())
        .output()
        .expect("the demo could be started");
    assert!(
        output.status.success(),
        "stdout: {:?}\nstderr: {:?}",
        stdout(&output),
        stderr(&output)
    );
    let text = stdout(&output);
    assert!(text.contains("\"bath.temperature\""), "{text}");

    let steps: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("each line is JSON"))
        .collect();
    assert_eq!(steps.len(), 6, "{text}");
    assert_eq!(steps[1]["step"], "read");
    let before = steps[1]["result"]["value"].as_f64().expect("a number");
    assert_eq!(before, 22.0);
    assert_eq!(steps[4]["step"], "read");
    let after = steps[4]["result"]["value"].as_f64().expect("a number");
    assert!(
        after > 22.0 && after < 65.0,
        "30 s after the setpoint went to 65 the bath has warmed part of the way: {after}"
    );
    assert_eq!(steps[5]["step"], "abort");
    assert_eq!(steps[5]["result"]["latched"], true);
}

// ─────────────────────────────────────────────────────────────────────

#[test]
fn usage_errors_exit_with_2_and_say_why() {
    let unknown = run(&["frobnicate"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(stderr(&unknown).contains("unrecognized subcommand"));

    // Only one transport flag, wherever on the line the two are given.
    // (`--device` takes every word after it, so it has to come last.)
    for args in [
        vec![
            "--mock",
            "--device",
            "examples/devices/thermal-bath.json",
            "discover",
        ],
        vec![
            "--mock",
            "discover",
            "--device",
            "examples/devices/thermal-bath.json",
        ],
        vec![
            "discover",
            "--mock",
            "--device",
            "examples/devices/thermal-bath.json",
        ],
    ] {
        let both = run(&args);
        assert_eq!(
            both.status.code(),
            Some(2),
            "{args:?}: only one transport flag"
        );
        assert!(
            stderr(&both).contains("cannot be used with"),
            "{:?}",
            stderr(&both)
        );
    }

    let none = quilt_mhs().output().expect("quilt-mhs runs");
    assert_eq!(none.status.code(), Some(2), "no command is usage");
    assert!(stderr(&none).contains("Usage:"));
}

#[test]
fn every_command_help_names_the_transport_flags() {
    for command in [
        "discover",
        "manifest",
        "read",
        "write",
        "program",
        "abort",
        "grant",
        "release",
        "preflight",
        "tick",
        "conformance",
        "run",
        "serve",
        "mcp",
    ] {
        let help = run(&[command, "--help"]);
        assert!(help.status.success(), "{command} --help");
        let text = stdout(&help);
        assert!(
            text.contains("Transport:")
                && text.contains("--mock")
                && text.contains("--device")
                && text.contains("--wire"),
            "{command} --help names the transport flags:\n{text}"
        );
        let short = run(&[command, "-h"]);
        assert!(short.status.success());
        assert!(
            stdout(&short).lines().count() < text.lines().count(),
            "{command}: --help says more than -h"
        );
    }
}

#[test]
fn quiet_prints_nothing_for_a_command_that_changes_the_device() {
    let written = run(&["--quiet", "write", "mock-thermal-01", "bath.setpoint", "65"]);
    assert!(written.status.success());
    assert_eq!(stdout(&written), "");

    let ticked = run(&["--quiet", "tick", "10"]);
    assert!(ticked.status.success());
    assert_eq!(stdout(&ticked), "");

    // A read is not a change, and a refusal is still reported.
    let read = run(&["--quiet", "read", "mock-thermal-01", "bath.temperature"]);
    assert_eq!(json_out(&read)["value"], 22.0);
    refused(
        &run(&[
            "--quiet",
            "write",
            "mock-thermal-01",
            "bath.setpoint",
            "150",
        ]),
        "safety_violation",
    );
}

#[test]
fn a_program_runs_all_of_its_steps_or_reports_where_it_stopped() {
    let fine = TempFile::new(
        "fine.json",
        r#"{"steps": [
            {"device": "mock-thermal-01", "channel": "pump.duty", "value": 50},
            {"device": "mock-thermal-01", "channel": "bath.setpoint", "value": 65.0}
        ]}"#,
    );
    let output = run(&["program", fine.name()]);
    assert!(output.status.success(), "stderr: {:?}", stderr(&output));
    assert_eq!(
        json_out(&output),
        json!({"accepted_steps": 2, "completed": true, "abort_reason": null})
    );

    let refused_step = TempFile::new(
        "refused.json",
        r#"{"steps": [
            {"device": "mock-thermal-01", "channel": "pump.duty", "value": 50},
            {"device": "mock-thermal-01", "channel": "bath.setpoint", "value": 200.0}
        ]}"#,
    );
    let output = run(&["program", refused_step.name()]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a program that did not complete"
    );
    let receipt = json_out(&output);
    assert_eq!(receipt["accepted_steps"], 1);
    assert_eq!(receipt["completed"], false);
    assert!(receipt["abort_reason"]
        .as_str()
        .is_some_and(|r| r.contains("safety violation")));

    // A file that is not a code file says so, with its path.
    let not_a_program = TempFile::new("bad.json", r#"{"stpes": []}"#);
    refused(&run(&["program", not_a_program.name()]), "transport");
    let not_a_value = TempFile::new(
        "not-a-value.json",
        r#"{"steps": [{"device": "mock-thermal-01", "channel": "pump.duty", "value": [50]}]}"#,
    );
    refused(&run(&["program", not_a_value.name()]), "bad_value");
    refused(
        &run(&["program", "examples/no-such-program.json"]),
        "transport",
    );
}

#[test]
fn errors_are_one_json_object_with_the_wire_spelling_of_their_kind() {
    refused(
        &run(&["read", "no-such-device", "bath.temperature"]),
        "unknown",
    );
    refused(
        &run(&["read", "mock-thermal-01", "no-such-channel"]),
        "unknown",
    );

    // Every kind the crate has: produced by a real command on one side
    // and by the library's own mapping on the other. Both spell it the
    // same. `aborted` needs a latched transport, which one command on a
    // fresh lab cannot hand to the next; `abort_needs_a_reason_...`
    // reads it off a served lab.
    use quilt_mhs::mhs::types::MhsError;
    use quilt_mhs::mhs::wire::WireErrorKind;
    assert_eq!(
        WireErrorKind::of(&MhsError::Aborted("why".into())).as_str(),
        "aborted"
    );
    let spellings: [(&str, MhsError, Vec<&str>); 6] = [
        (
            "unknown",
            MhsError::Unknown("x".into()),
            vec!["read", "no-such-device", "c"],
        ),
        (
            "safety_violation",
            MhsError::SafetyViolation("d:c".into(), "why".into()),
            vec!["write", "mock-thermal-01", "bath.setpoint", "150"],
        ),
        (
            "grant_required",
            MhsError::GrantRequired("d:c".into()),
            vec!["write", "mock-arm-01", "gripper.cmd", "1"],
        ),
        (
            "bad_value",
            MhsError::BadValue("v".into()),
            vec!["write", "mock-thermal-01", "bath.setpoint", "hot"],
        ),
        ("not_monotonic", MhsError::NotMonotonic, vec!["tick", "nan"]),
        (
            "transport",
            MhsError::Transport("t".into()),
            vec!["--wire", "no-such-mhs-server-xyz", "discover"],
        ),
    ];
    for (kind, error, args) in &spellings {
        assert_eq!(
            WireErrorKind::of(error).as_str(),
            *kind,
            "the library: {error}"
        );
        refused(&run(args), kind);
    }
}
