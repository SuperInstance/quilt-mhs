//! The `quilt-mhs` binary under abuse, driven from a shell: one process
//! per command, through its public interface only — the argument line,
//! stdin and stdout, the exit status — and the Python reference client
//! over a real pipe.
//!
//! Every test asserts the behaviour the help and the module docs promise.
//! A test whose name begins with `x_` asserts the behaviour the surface
//! *should* have and fails on the defect it names; nothing here is
//! weakened to pass. Attacks that held are kept as they are, so a
//! regression fails here first.
//!
//! Every test runs from the repository root, so the paths the help names
//! are the paths the tests use.

use serde_json::{json, Value};
use std::io::{BufReader, Read, Write};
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

/// Run `quilt-mhs <args...>` to completion, with nothing on stdin.
fn run(args: &[&str]) -> Output {
    quilt_mhs()
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("quilt-mhs could be started")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

/// The one JSON document a command printed on stdout.
fn json_out(output: &Output) -> Value {
    serde_json::from_str(stdout(output).trim()).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON document ({e}): {:?}",
            stdout(output)
        )
    })
}

/// The error object a failed command printed on stderr: exactly
/// `{"error": {"kind", "message"}}`, nothing else on the stream.
fn error_out(output: &Output) -> (String, String) {
    let text = stderr(output);
    let error: Value = serde_json::from_str(text.trim())
        .unwrap_or_else(|e| panic!("stderr is not one JSON error object ({e}): {text:?}"));
    assert_eq!(error.as_object().map(|o| o.len()), Some(1), "{error}");
    let error = &error["error"];
    assert_eq!(error.as_object().map(|o| o.len()), Some(2), "{error}");
    let kind = error["kind"].as_str().expect("kind is a string");
    let message = error["message"].as_str().expect("message is a string");
    assert!(!message.is_empty(), "{error}");
    (kind.to_owned(), message.to_owned())
}

/// Assert a command was refused: exit status 1, nothing on stdout, and
/// one JSON error object on stderr whose kind is `kind`.
fn refused(output: &Output, kind: &str) -> String {
    assert_eq!(
        output.status.code(),
        Some(1),
        "stderr: {:?}",
        stderr(output)
    );
    assert_eq!(stdout(output), "", "a refused command prints nothing");
    let (got, message) = error_out(output);
    assert_eq!(got, kind, "{message}");
    message
}

/// Assert a command line was refused before anything ran: exit status 2,
/// nothing on stdout, and an explanation on stderr.
fn usage(output: &Output, needle: &str) {
    assert_eq!(
        output.status.code(),
        Some(2),
        "a usage error is exit status 2: {:?}",
        stderr(output)
    );
    assert_eq!(stdout(output), "", "a usage error prints nothing");
    assert!(stderr(output).contains(needle), "{:?}", stderr(output));
}

/// A file in the temporary directory that removes itself when the test
/// ends, however it ends.
struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str, text: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("quilt-mhs-red-{}-{name}", std::process::id()));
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

/// A directory in the temporary directory that removes itself when the
/// test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("quilt-mhs-red-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).expect("the temporary directory can be created");
        TempDir(path)
    }

    fn name(&self) -> &str {
        self.0.to_str().expect("the temporary path is UTF-8")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An executable script in the temporary directory: a wire server that
/// misbehaves on purpose.
#[cfg(unix)]
struct TempScript(PathBuf);

#[cfg(unix)]
impl TempScript {
    fn new(name: &str, body: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let path =
            std::env::temp_dir().join(format!("quilt-mhs-red-{}-{name}.sh", std::process::id()));
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("the script can be written");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("the script can be made executable");
        TempScript(path)
    }

    fn name(&self) -> &str {
        self.0.to_str().expect("the temporary path is UTF-8")
    }
}

#[cfg(unix)]
impl Drop for TempScript {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `quilt-mhs serve` or `quilt-mhs mcp` with its stdin and stdout on
/// pipes.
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
            .stderr(Stdio::piped())
            .spawn()
            .expect("the server could be started");
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
        let mut stderr = child.stderr.take().expect("stderr is piped");
        // Drain stderr alongside stdout so a chatty server cannot block.
        let _ = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        });
        Served {
            child,
            stdin,
            stdout,
        }
    }

    /// Write every line, each ended by a newline.
    fn feed(&mut self, lines: &[String]) {
        for line in lines {
            writeln!(self.stdin, "{line}").expect("the request can be written");
        }
        self.stdin.flush().expect("the requests are flushed");
    }

    /// Close the input, read every response line, and wait for the server
    /// to stop. Returns the lines and the exit status.
    fn finish(mut self) -> (Vec<String>, Option<i32>) {
        drop(self.stdin);
        let mut text = String::new();
        self.stdout
            .read_to_string(&mut text)
            .expect("the responses can be read");
        let status = self.child.wait().expect("the server can be waited for");
        assert!(
            text.is_empty() || text.ends_with('\n'),
            "every response line ends with a newline: {text:?}"
        );
        let lines = text.lines().map(str::to_owned).collect();
        (lines, status.code())
    }
}

// ═══════════════════════════════════════════════════════════════════════
// 1. `<VALUE>`
// ═══════════════════════════════════════════════════════════════════════

/// A word that is not JSON is a string, and a number channel refuses it
/// as a string — whatever it looks like: a trailing dot, a leading plus,
/// a number too large for JSON, hex, `Infinity`, `NaN`, padded zeros.
#[test]
fn a_value_that_is_not_json_is_a_string_and_a_number_channel_refuses_it() {
    for text in [
        "65.", ".", "+65", "1e400", "1e309", "-", "0x10", "0b11", "Infinity", "NaN", "00", "01",
        ".5", "1_000", "1e", "٦٥",
    ] {
        let message = refused(
            &run(&["write", "mock-thermal-01", "bath.setpoint", text]),
            "bad_value",
        );
        assert!(
            message.contains(&format!("got Str({text:?})")),
            "{text:?}: {message}"
        );
    }
    // What is JSON is JSON: the device is told the shape it was given.
    for (text, shape) in [
        ("true", "got Bool(true)"),
        ("null", "got Null"),
        ("\"hot\"", "got Str(\"hot\")"),
        ("[65]", "arrays are not MHS values"),
        (r#"{"Float": 65}"#, "objects are not MHS values"),
    ] {
        let message = refused(
            &run(&["write", "mock-thermal-01", "bath.setpoint", text]),
            "bad_value",
        );
        assert!(message.contains(shape), "{text:?}: {message}");
    }
    // And a number is a number: spelled as written, integer or float.
    for (text, value) in [
        ("65", json!(65)),
        ("65.0", json!(65.0)),
        ("1e2", json!(100.0)),
        ("-0", json!(-0.0)),
        ("5e-324", json!(5e-324)),
    ] {
        let output = run(&["write", "mock-thermal-01", "bath.setpoint", text]);
        assert!(output.status.success(), "{text}: {:?}", stderr(&output));
        assert_eq!(json_out(&output)["value"], value, "{text}");
    }
}

/// An empty value, a blank one, and a very long one are strings too: each
/// is refused with one JSON object on stderr — never a panic, never a
/// partial line — and the long one comes back whole.
#[test]
fn an_empty_blank_or_very_long_value_is_one_json_error() {
    for (text, shape) in [
        ("", "got Str(\"\")"),
        (" ", "got Str(\" \")"),
        ("\t", "got Str(\"\\t\")"),
    ] {
        let message = refused(
            &run(&["write", "mock-thermal-01", "bath.setpoint", text]),
            "bad_value",
        );
        assert!(message.contains(shape), "{text:?}: {message}");
    }
    // 120 000 characters, under the kernel's limit for one argument.
    let long = "x".repeat(120_000);
    let message = refused(
        &run(&["write", "mock-thermal-01", "bath.setpoint", &long]),
        "bad_value",
    );
    assert!(
        message.ends_with(&format!("got Str(\"{long}\")")),
        "{}…",
        &message[..80]
    );
    // The same value through preflight, which reads VALUE the same way.
    let output = run(&["preflight", "mock-thermal-01", "bath.setpoint", "hot"]);
    assert!(output.status.success());
    let report = json_out(&output);
    assert_eq!(report["accepted"], false);
    assert!(
        report["violations"][0]
            .as_str()
            .is_some_and(|v| v.contains("got Str(\"hot\")")),
        "{report}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 2. Device ids and reasons
// ═══════════════════════════════════════════════════════════════════════

/// A device id is looked up verbatim: path fragments, spaces, case and
/// an empty string are simply no device, and the error says which id it
/// looked for.
#[test]
fn a_device_id_is_looked_up_verbatim() {
    for device in [
        "../mock-thermal-01",
        "mock thermal 01",
        "mock-thermal-01/..",
        "..",
        "",
        "MOCK-THERMAL-01",
        "mock-thermal-01 ",
        " mock-thermal-01",
        "\"mock-thermal-01\"",
    ] {
        let message = refused(&run(&["read", device, "bath.temperature"]), "unknown");
        assert_eq!(message, format!("unknown device or channel: {device}"));
        let message = refused(&run(&["write", device, "bath.setpoint", "65"]), "unknown");
        assert_eq!(message, format!("unknown device or channel: {device}"));
        let message = refused(&run(&["abort", device, "--reason", "red team"]), "unknown");
        assert_eq!(message, format!("unknown device or channel: {device}"));
    }
    // `--device` takes a path, and a path with `..` in it is a path. The
    // path steps out of the checkout and back in under the checkout's own
    // name, so it names this checkout's file wherever it is checked out.
    let checkout = root()
        .file_name()
        .expect("the repository root is a directory")
        .to_owned();
    let device = root()
        .join("..")
        .join(&checkout)
        .join("examples/devices/thermal-bath.json");
    let output = run(&[
        "--device",
        device.to_str().expect("the device path is UTF-8"),
        "discover",
    ]);
    assert!(output.status.success(), "{:?}", stderr(&output));
    assert_eq!(json_out(&output), json!(["mock-thermal-01"]));
}

/// A reason must say something: every blank spelling is a usage error
/// (exit 2) before the device is touched, and a reason that says
/// anything is recorded verbatim — quotes, newlines and all.
#[test]
fn a_reason_must_say_something_and_is_then_recorded_verbatim() {
    for blank in ["", " ", "   ", "\t", "\n", " \t\r\n ", "\u{a0}", "\u{2028}"] {
        let output = run(&["abort", "mock-arm-01", "--reason", blank]);
        usage(&output, "--reason");
        assert!(
            stderr(&output).contains("must say why"),
            "{:?}",
            stderr(&output)
        );
    }
    usage(
        &run(&["abort", "mock-arm-01", "--reason"]),
        "a value is required",
    );
    usage(
        &run(&["abort", "mock-arm-01", "--reason", "a", "--reason", "b"]),
        "cannot be used multiple times",
    );
    for reason in [
        "why not",
        "line 1\nline 2 \"quoted\" \\ backslash",
        "中文理由 \u{1f6a8}",
        "\u{1}",
    ] {
        let output = run(&["abort", "mock-arm-01", "--reason", reason]);
        assert!(output.status.success(), "{reason:?}: {:?}", stderr(&output));
        assert_eq!(
            json_out(&output),
            json!({"device": "mock-arm-01", "reason": reason, "latched": true})
        );
    }
    // The attached spelling works too, and is the one for a reason that
    // starts with a dash: on its own, clap takes that for a flag.
    usage(
        &run(&["abort", "mock-arm-01", "--reason", "--reason"]),
        "a value is required",
    );
    let output = run(&["abort", "mock-arm-01", "--reason=--reason"]);
    assert!(output.status.success());
    assert_eq!(json_out(&output)["reason"], "--reason");
}

// ═══════════════════════════════════════════════════════════════════════
// 3. Channels and code files
// ═══════════════════════════════════════════════════════════════════════

/// A channel that can only be read cannot be written, dry-run or
/// granted: it is `unknown` to every command that would change it.
#[test]
fn a_readable_only_channel_is_unknown_to_every_command_that_writes() {
    for args in [
        vec!["write", "mock-thermal-01", "bath.temperature", "65"],
        vec!["preflight", "mock-thermal-01", "bath.temperature", "65"],
        vec!["write", "mock-laser-01", "lock.state", "2"],
        vec!["write", "mock-thermal-01", "no.such.channel", "65"],
    ] {
        let message = refused(&run(&args), "unknown");
        assert!(
            message.ends_with(&format!(":{}", args[2])),
            "{args:?}: {message}"
        );
    }
    // A channel that does not exist, and an empty channel name.
    refused(
        &run(&["read", "mock-thermal-01", "no.such.channel"]),
        "unknown",
    );
    refused(&run(&["read", "mock-thermal-01", ""]), "unknown");
}

/// `program` runs a code file and nothing else: a scenario file, a file
/// that is not JSON, a directory or a missing file is refused before any
/// step runs, and the error names the file. A value in the tagged form is
/// refused as a value, naming the step.
#[test]
fn program_refuses_every_file_that_is_not_a_code_file_before_any_step_runs() {
    let scenario = refused(
        &run(&["program", "examples/incubator_loop.json"]),
        "transport",
    );
    assert!(
        scenario.contains("examples/incubator_loop.json"),
        "{scenario}"
    );
    assert!(scenario.contains("$type"), "{scenario}");

    let tagged = TempFile::new(
        "tagged.json",
        r#"{"steps": [{"device": "mock-thermal-01", "channel": "pump.duty", "value": {"Float": 1.0}}]}"#,
    );
    let message = refused(&run(&["program", tagged.name()]), "bad_value");
    assert!(message.contains(tagged.name()), "{message}");
    assert!(message.contains("step 0"), "{message}");
    assert!(message.contains("objects are not MHS values"), "{message}");

    let tagged_int = TempFile::new(
        "tagged-int.json",
        r#"{"steps": [{"device": "mock-thermal-01", "channel": "pump.duty", "value": {"Int": 1}}, {"device": "mock-thermal-01", "channel": "pump.duty", "value": 50}]}"#,
    );
    let message = refused(&run(&["program", tagged_int.name()]), "bad_value");
    assert!(message.contains("step 0"), "{message}");

    for (name, text, needle) in [
        ("empty.json", "", "EOF"),
        ("blank.json", " \n\n", "EOF"),
        ("notjson.json", "not json", "json:"),
        ("bom.json", "\u{feff}{\"steps\": []}", "json:"),
        ("array.json", "[]", "invalid length"),
        ("extra.json", "{\"steps\": [], \"why\": 1}", "unknown field"),
        (
            "no-value.json",
            "{\"steps\": [{\"device\": \"mock-thermal-01\", \"channel\": \"pump.duty\"}]}",
            "missing field `value`",
        ),
        (
            "big.json",
            "{\"steps\": [{\"device\": \"mock-thermal-01\", \"channel\": \"pump.duty\", \"value\": 1e400}]}",
            "number out of range",
        ),
    ] {
        let file = TempFile::new(name, text);
        let message = refused(&run(&["program", file.name()]), "transport");
        assert!(message.contains(file.name()), "{message}");
        assert!(message.contains(needle), "{name}: {message}");
    }
    let message = refused(&run(&["program", root().to_str().unwrap()]), "transport");
    assert!(message.contains("Is a directory"), "{message}");
    let message = refused(&run(&["program", "/no/such/code-file.json"]), "transport");
    assert!(message.contains("No such file"), "{message}");

    // A code file the device refuses part-way is exit 1 with the receipt
    // on stdout — the receipt is the answer, not an error.
    let refused_step = TempFile::new(
        "refused.json",
        r#"{"steps": [{"device": "mock-thermal-01", "channel": "pump.duty", "value": "hot"}]}"#,
    );
    let output = run(&["program", refused_step.name()]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr(&output), "");
    let receipt = json_out(&output);
    assert_eq!(receipt["accepted_steps"], 0);
    assert_eq!(receipt["completed"], false);
    assert!(
        receipt["abort_reason"]
            .as_str()
            .is_some_and(|r| r.contains("got Str(\"hot\")")),
        "{receipt}"
    );
}

/// `--device` files that are missing, directories or not device specs are
/// transport errors that name the path; an empty path is a usage error.
#[test]
fn device_files_that_are_missing_a_directory_or_not_a_device_are_refused() {
    let directory = TempDir::new("a-directory");
    let not_json = TempFile::new("device-not-json.json", "not json");
    let scenario = TempFile::new(
        "device-scenario.json",
        r#"{"$type": "Scenario", "name": "x", "transport": "mock", "steps": []}"#,
    );
    let empty = TempFile::new("device-empty.json", "");
    for (path, needle) in [
        ("/no/such/device.json", "No such file or directory"),
        (directory.name(), "Is a directory"),
        (not_json.name(), "json:"),
        (scenario.name(), "unknown field `$type`"),
        (empty.name(), "EOF"),
    ] {
        let message = refused(&run(&["--device", path, "discover"]), "transport");
        assert!(message.contains(path), "{message}");
        assert!(message.contains(needle), "{path}: {message}");
        // The same file is refused for every command, servers included.
        let output = run(&["serve", "--device", path]);
        refused(&output, "transport");
        let output = run(&["mcp", "--device", path]);
        refused(&output, "transport");
    }
    usage(&run(&["--device", "", "discover"]), "a value is required");
}

// ═══════════════════════════════════════════════════════════════════════
// 4. Transports
// ═══════════════════════════════════════════════════════════════════════

/// Only one transport flag may be given, wherever on the line the two
/// stand, and the refusal names both.
#[test]
fn two_transport_flags_together_are_a_usage_error() {
    let bath = "examples/devices/thermal-bath.json";
    for (args, first, second) in [
        (
            vec!["--mock", "--wire", "srv", "discover"],
            "--mock",
            "--wire",
        ),
        (
            vec!["discover", "--mock", "--wire", "srv"],
            "--mock",
            "--wire",
        ),
        (
            vec!["--mock", "discover", "--wire", "srv"],
            "--mock",
            "--wire",
        ),
        (
            vec!["--mock", "--device", bath, "discover"],
            "--mock",
            "--device",
        ),
        (
            vec!["--device", bath, "--mock", "discover"],
            "--device",
            "--mock",
        ),
        (
            vec!["discover", "--mock", "--device", bath],
            "--mock",
            "--device",
        ),
        (
            vec!["--device", bath, "--wire", "srv", "discover"],
            "--device",
            "--wire",
        ),
    ] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(stderr(&output).contains("cannot be used with"), "{args:?}");
        assert!(stderr(&output).contains(&format!("`{first}`")), "{args:?}");
        assert!(stderr(&output).contains(&format!("`{second}`")), "{args:?}");
        assert_eq!(stdout(&output), "");
    }
    usage(
        &run(&["--mock", "--mock", "discover"]),
        "cannot be used multiple times",
    );
    // The one exception the help warns about: `--wire` takes every word
    // after it, a later flag included, so the flag is the server's to
    // choke on — and the error says so, naming the command it tried.
    let message = refused(&run(&["--wire", "srv", "--mock", "discover"]), "transport");
    assert!(message.contains("cannot start `srv --mock`"), "{message}");
    // `run` takes no transport flag at all.
    for args in [
        vec!["--mock", "run", "examples/incubator_loop.json"],
        vec!["run", "examples/incubator_loop.json", "--mock"],
        vec!["--wire", "srv", "run", "examples/incubator_loop.json"],
    ] {
        usage(&run(&args), "cannot be used with `run`");
    }
}

/// A wire server that cannot be started, exits before answering, prints
/// garbage, or answers something that is not a response, is a transport
/// error: exit 1, one JSON object on stderr, nothing on stdout.
#[test]
#[cfg(unix)]
fn a_wire_server_that_cannot_start_or_answer_is_a_transport_error() {
    for (args, needle) in [
        (
            vec!["--wire", "no-such-mhs-server-xyz", "discover"],
            "cannot start `no-such-mhs-server-xyz`",
        ),
        (vec!["--wire", "/tmp", "discover"], "cannot start `/tmp`"),
        (vec!["--wire", "", "discover"], "the wire command is empty"),
    ] {
        let message = refused(&run(&args), "transport");
        assert!(message.contains(needle), "{args:?}: {message}");
    }
    // Every server that misbehaves this way is a transport fault, and the
    // fault reaches the client by one of two roads: the child's line is
    // there to be read (the read reports what it said), or the child is
    // gone before the request flushes (the write fails with EPIPE). Which
    // road wins is a scheduling race, so these cases pin the CLASS —
    // `refused` has already pinned exit 1, empty stdout and kind
    // `transport` — and name the fault the server's own misbehaviour
    // should report when the read gets there first.
    let misbehaving = [
        ("dies", "exit 3", "connection closed"),
        (
            "garbage",
            "echo 'starting up, please wait'\nexit 0",
            "response is not JSON",
        ),
        (
            "not-a-response",
            "echo '{\"id\": 1, \"result\": []}'\nexit 0",
            "response has no boolean `ok` member",
        ),
        (
            "wrong-id",
            "echo '{\"id\": 99, \"ok\": true, \"result\": []}'\nexit 0",
            "response id mismatch",
        ),
    ];
    for (name, body, needle) in misbehaving {
        let script = TempScript::new(name, body);
        let message = refused(&run(&["--wire", script.name(), "discover"]), "transport");
        assert!(
            message.contains(needle) || message.contains("Broken pipe"),
            "{name}: expected {needle:?} or the write to fail, got {message}"
        );
    }
}

/// A transport this process is asked to SERVE is checked first (F2).
/// `--wire` hands `serve`/`mcp` whatever its child declares, and a peer
/// trusts the manifest it reads: so a device publishing a manifest that
/// would not be served is refused at startup, naming the device, rather
/// than served. A transport that publishes a valid one is served.
#[test]
#[cfg(unix)]
fn a_served_wire_transport_is_validated_before_it_is_served() {
    // Two canned answers in the order the client asks: `discover`, then
    // `manifest`. The manifest is the F4 hole — a writable enum with no
    // bound, so an index of any size is a legal write.
    let bad_manifest = r#"{"device_id":"bad-01","model":"x","firmware":"0","tags":[],"readable":[],"writable":[{"name":"stage.mode","writable":true,"kind":"enum"}],"safety":{"channel_limits":{},"max_write_rate_hz":{},"destructive_requires_grant":true,"abort_supported":true},"transport":"test"}"#;
    let bad = TempScript::new(
        "bad-manifest-server",
        &format!(
            "read -r _line\nprintf '%s\\n' '{{\"id\":1,\"ok\":true,\"result\":[\"bad-01\"]}}'\nread -r _line\nprintf '%s\\n' '{{\"id\":2,\"ok\":true,\"result\":{bad_manifest}}}'\n"
        ),
    );
    for command in ["serve", "mcp"] {
        let message = refused(&run(&[command, "--wire", bad.name()]), "transport");
        assert!(message.contains("bad-01"), "{command}: {message}");
        assert!(
            message.contains("publishes an invalid manifest"),
            "{command}: {message}"
        );
    }
    // Control: the same server with a bounded enum is served — `serve`
    // reads its stdin, which is closed here, and exits cleanly.
    let good_manifest = bad_manifest.replace(
        r#"{"name":"stage.mode","writable":true,"kind":"enum"}"#,
        r#"{"name":"stage.mode","writable":true,"kind":"enum","range":[0.0,3.0]}"#,
    );
    let good = TempScript::new(
        "good-manifest-server",
        &format!(
            "read -r _line\nprintf '%s\\n' '{{\"id\":1,\"ok\":true,\"result\":[\"bad-01\"]}}'\nread -r _line\nprintf '%s\\n' '{{\"id\":2,\"ok\":true,\"result\":{good_manifest}}}'\n"
        ),
    );
    let output = run(&["serve", "--wire", good.name()]);
    assert!(output.status.success(), "{:?}", stderr(&output));
    // Control: the mock lab is served too, and always was.
    let output = run(&["serve", "--mock"]);
    assert!(output.status.success(), "{:?}", stderr(&output));
}

// ═══════════════════════════════════════════════════════════════════════
// 5. `tick`
// ═══════════════════════════════════════════════════════════════════════

/// `tick` takes a finite positive number and nothing else: what parses
/// as a number but is not one is refused by the device (`not_monotonic`,
/// exit 1); what does not parse is a usage error (exit 2).
#[test]
fn tick_takes_a_positive_finite_number_and_nothing_else() {
    for dt in [
        "-1", "-5", "-0", "0", "nan", "NaN", "inf", "-inf", "infinity", "1e400", "1e-400",
    ] {
        refused(&run(&["tick", dt]), "not_monotonic");
    }
    refused(&run(&["tick", "--", "-5"]), "not_monotonic");
    for dt in ["0x10", "", "1_0", "1,5", "abc", "5s", "1e", "."] {
        let output = run(&["tick", dt]);
        assert_eq!(output.status.code(), Some(2), "{dt:?}");
        assert!(stderr(&output).contains("invalid value"), "{dt:?}");
    }
    for (dt, clock) in [
        ("+5", json!(5.0)),
        ("5e-324", json!(5e-324)),
        ("1e2", json!(100.0)),
    ] {
        let output = run(&["tick", dt]);
        assert!(output.status.success(), "{dt}: {:?}", stderr(&output));
        assert_eq!(json_out(&output), clock, "{dt}");
    }
    usage(&run(&["tick"]), "<DT>");
    usage(&run(&["tick", "1", "2"]), "unexpected argument");
}

// ═══════════════════════════════════════════════════════════════════════
// 6. Conformance and scenarios
// ═══════════════════════════════════════════════════════════════════════

/// A transport that cannot exercise a check is told so: every skip is
/// marked `SKIP` with its reason, the summary counts the skips, and a
/// skip is not printed as a pass.
#[test]
fn conformance_skips_honestly_what_the_transport_cannot_exercise() {
    let output = run(&[
        "--device",
        "examples/devices/thermal-bath.json",
        "conformance",
    ]);
    assert!(output.status.success(), "{:?}", stderr(&output));
    let table = stdout(&output);
    let skips: Vec<&str> = table
        .lines()
        .filter(|line| line.contains("   SKIP"))
        .collect();
    assert!(!skips.is_empty(), "{table}");
    for skip in &skips {
        assert!(skip.contains(" — "), "a skip carries its reason: {skip}");
        assert!(
            skip.contains("single-device")
                || skip.contains("no destructive channel")
                || skip.contains("no non-destructive writable channel"),
            "{skip}"
        );
    }
    assert!(!table.contains("FAIL"), "{table}");
    let summary = table.lines().last().unwrap();
    assert!(summary.starts_with("17 checks: "), "{summary}");
    assert!(
        summary.contains(&format!("{} skipped", skips.len())),
        "{summary} for {skips:?}"
    );
    assert!(summary.contains("0 failed"), "{summary}");

    // The mock lab exercises every check.
    let output = run(&["conformance"]);
    assert!(output.status.success());
    let table = stdout(&output);
    assert!(!table.contains("SKIP"), "{table}");
    assert!(table.contains("17 passed, 0 failed, 0 skipped"), "{table}");
}

/// `run` takes its transport from the scenario file: a `quilt_demo`
/// scenario runs on the demo sheet and a `mock` one on the mock lab,
/// each from a fresh transport, with no flag to change that.
#[test]
fn run_takes_its_transport_from_the_scenario_file() {
    for scenario in [
        "examples/abort_recovery.json",
        "examples/incubator_loop.json",
    ] {
        let output = run(&["run", scenario]);
        assert!(output.status.success(), "{scenario}: {:?}", stderr(&output));
        assert!(stdout(&output).contains("PASS"), "{scenario}");
        // The same scenario again: the same report, from a fresh transport.
        let again = run(&["run", scenario]);
        assert_eq!(stdout(&again), stdout(&output), "{scenario}");
    }
    // Files that are not scenarios are refused, naming the file.
    let message = refused(&run(&["run", "examples/devices/laser.json"]), "transport");
    assert!(message.contains("examples/devices/laser.json"), "{message}");
    let message = refused(&run(&["run", "/no/such/scenario.json"]), "transport");
    assert!(message.contains("No such file"), "{message}");
    // A scenario that fails is exit 1 and says which step.
    let failing = TempFile::new(
        "failing.json",
        r#"{"$type":"Scenario","name":"failing","transport":"mock","steps":[
            {"op":"bind_device","cell":"set","device":"mock-thermal-01","channel":"bath.setpoint"},
            {"op":"effect","cell":"set","value":250.0}
        ]}"#,
    );
    let output = run(&["run", failing.name()]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr(&output), "");
    assert!(
        stdout(&output).contains("FAIL at step 1"),
        "{}",
        stdout(&output)
    );
}

/// `run` prints the library's report the way every other command prints
/// its answer: as lines. (`Out::text` promises the library's text "with
/// its trailing newline"; the report's own `Display` ends without one,
/// so the newline is the CLI's to add. It did not at the commit this
/// round started from, and the shell prompt sat on the `PASS` line.)
#[test]
fn run_ends_its_report_with_a_newline() {
    for scenario in [
        "examples/incubator_loop.json",
        "examples/abort_recovery.json",
    ] {
        let output = run(&["run", scenario]);
        assert!(output.status.success(), "{scenario}: {:?}", stderr(&output));
        let text = stdout(&output);
        assert!(text.contains("PASS"), "{scenario}");
        assert!(
            text.ends_with('\n'),
            "{scenario}: the report ends without a newline"
        );
    }
    // A failing report too.
    let failing = TempFile::new(
        "failing-nl.json",
        r#"{"$type":"Scenario","name":"failing","transport":"mock","steps":[
            {"op":"bind_device","cell":"set","device":"mock-thermal-01","channel":"bath.setpoint"},
            {"op":"effect","cell":"set","value":250.0}
        ]}"#,
    );
    let output = run(&["run", failing.name()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).ends_with('\n'), "{:?}", stdout(&output));
}

// ═══════════════════════════════════════════════════════════════════════
// 7. The servers: nothing on stdout but protocol lines
// ═══════════════════════════════════════════════════════════════════════

/// Fifty lines of garbage — and a few that are almost right — that every
/// server owes a response to: each is either not JSON, not an object, or
/// carries an `id`.
fn garbage() -> Vec<String> {
    [
        r#"not json"#,
        r#"{"unterminated"#,
        r#"[]"#,
        r#""a string""#,
        r#"123"#,
        r#"null"#,
        r#"true"#,
        r#"{"id":"str","method":"discover","params":{}}"#,
        r#"{"id":-1,"method":"discover","params":{}}"#,
        r#"{"id":1.5,"method":"discover","params":{}}"#,
        r#"{"id":true,"method":"discover","params":{}}"#,
        r#"{"id":[],"method":"discover","params":{}}"#,
        r#"{"id":{},"method":"x"}"#,
        r#"{"id":1,"method":123,"params":{}}"#,
        r#"{"id":2}"#,
        r#"{"id":3,"method":"discover","params":[]}"#,
        r#"{"id":4,"method":"discover","params":{"x":1},"extra":1}"#,
        r#"{"id":5,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":{"Float":65}}}"#,
        r#"{"id":6,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":[1]}}"#,
        r#"{"id":7,"method":"poll","params":{"dt":"5"}}"#,
        r#"{"id":8,"method":"poll","params":{"dt":"nan"}}"#,
        r#"{"id":9,"method":"disturb","params":{"device":"mock-laser-01","channel":"lock.state","value":2}}"#,
        r#"{"id":10,"method":"abort","params":{"device":"mock-arm-01","reason":""}}"#,
        r#"{"id":11,"method":"run_program","params":{"steps":[1]}}"#,
        r#"{"id":12,"method":"tools/call","params":{"name":"mhs_disturb","arguments":{}}}"#,
        r#"{"id":13,"method":"tools/call","params":{"name":"mhs_write","arguments":{"value":{"Float":65}}}}"#,
        r#"{"id":14,"method":"read","params":{"device":1,"channel":2}}"#,
        r#"{"id":15,"method":"manifest","params":{"device":null}}"#,
        r#"{"id":16,"method":"DISCOVER","params":{}}"#,
        r#"{"id":17,"method":" discover","params":{}}"#,
        r#"{"id":18,"method":"discover","params":{}} trailing"#,
        r#"{"id":19,"id":20,"method":"discover","params":{}}"#,
        r#"{"id":18446744073709551616,"method":"discover","params":{}}"#,
        r#"{"id":21,"method":"discover","params":{"_meta":{}}}"#,
        r#"{"id":22,"jsonrpc":"1.0","method":"ping"}"#,
        r#"{"id":23,"jsonrpc":"2.0","method":"ping","params":null}"#,
        r#"{"id":24,"jsonrpc":"2.0","method":"tools/call","params":{"name":5}}"#,
        r#"{"id":25,"jsonrpc":"2.0","method":"tools/call","params":{"name":"mhs_poll","arguments":{"dt":"5"}}}"#,
        r#"{"id":26,"jsonrpc":"2.0","method":"tools/call","params":{"name":"mhs_read","arguments":{"device":"mock-thermal-01","channel":"bath.temperature","extra":1}}}"#,
        r#"{"id":27,"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":999}}"#,
        r#"{"id":28,"jsonrpc":2.0,"method":"ping"}"#,
        r#"{"id":29,"method":"ping","params":{"a":{"b":{"c":[1,2,3]}}}}"#,
        r#"{"id":30,"method":"write","params":{"device":"../x","channel":"y","value":"\u0000"}}"#,
        "\t{\"id\":31,\"method\":\"discover\",\"params\":{}}",
        "                                                                  {\"id\":32,\"method\":\"ping\"}",
        r#"{"id":33,"method":"abort","params":{"device":"mock-arm-01","reason":"\u0000"}}"#,
        r#"{"id":34,"method":"poll","params":{"dt":1e400}}"#,
        r#"{"id":35,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":1e400}}"#,
        r#"{"id":36,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":65}"#,
        r#"{"id":37,"method":"manifest","params":{"device":"mock-thermal-01","device":"mock-arm-01"}}"#,
        r#"{"id":38,"method":"","params":{}}"#,
        r#"{"id":39,"method":"discover","params":"{}"}"#,
        r#"[{"id":40,"method":"discover","params":{}}]"#,
        r#"{"id":41,"method":"discover","params":{},"jsonrpc":"2.0","extra":[1,2,3,{"x":null}]}"#,
        r#"{"id":42,"method":"abort","params":{"device":"mock-arm-01","reason":5}}"#,
        r#"{"id":43,"method":"hold_grant","params":{"device":"mock-arm-01"}}"#,
        "{\"id\":44,\"method\":\"read\",\"params\":{\"device\":\"mock-thermal-01\",\"channel\":\"bath.temperature\",\"value\":\"\\u0000\\ud83d\\udea0\"}}",
        r#"{"id":45,"method":"release_grant","params":{"device":1,"channel":2,"value":3,"dt":4}}"#,
        r#"{"id":46,"method":"poll"}"#,
        r#"{"id":47,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":null}}"#,
        r#"{"id":48,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":true}}"#,
        r#"{"id":49,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":"65"}}"#,
        r#"{"id":50,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":-0.0}}"#,
    ]
    .iter()
    .map(|line| (*line).to_owned())
    .collect()
}

/// `serve` writes nothing to stdout but wire responses, whatever it is
/// given: fifty-odd lines of garbage and the request that follows are
/// answered by exactly one line each, each one JSON with an `id`, a
/// boolean `ok` and exactly one of `result` and `error`.
#[test]
fn serve_prints_nothing_but_wire_responses_whatever_it_is_given() {
    let mut lines = garbage();
    assert!(lines.len() >= 50, "{} lines of garbage", lines.len());
    lines.push(r#"{"id":999,"method":"read","params":{"device":"mock-thermal-01","channel":"bath.temperature"}}"#.to_owned());
    let mut served = Served::spawn(&["serve"]);
    served.feed(&lines);
    let (responses, code) = served.finish();
    assert_eq!(code, Some(0), "the server stops cleanly at end of input");
    assert_eq!(responses.len(), lines.len(), "{responses:#?}");
    for (line, response) in lines.iter().zip(&responses) {
        let response: Value = serde_json::from_str(response)
            .unwrap_or_else(|e| panic!("not JSON ({e}) for {line}: {response}"));
        assert!(response.get("id").is_some(), "no id for {line}: {response}");
        assert!(response["ok"].is_boolean(), "no ok for {line}: {response}");
        assert!(
            response.get("result").is_some() != response.get("error").is_some(),
            "exactly one of result and error for {line}: {response}"
        );
        if let Some(error) = response.get("error") {
            assert!(
                error["kind"].is_string() && error["message"].is_string(),
                "{response}"
            );
        }
    }
    // The last response is the read that followed the garbage.
    let last: Value = serde_json::from_str(responses.last().unwrap()).unwrap();
    assert_eq!(last["id"], 999);
    assert_eq!(last["ok"], true);
    assert_eq!(last["result"]["value"], 22.0);
}

/// `mcp` writes nothing to stdout but JSON-RPC responses, whatever it is
/// given: the same garbage and the request that follows are answered by
/// exactly one line each, each `jsonrpc: "2.0"` with an `id` and exactly
/// one of `result` and `error`.
#[test]
fn mcp_prints_nothing_but_json_rpc_responses_whatever_it_is_given() {
    let mut lines = garbage();
    lines.push(r#"{"jsonrpc":"2.0","id":999,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":"mock-thermal-01","channel":"bath.temperature"}}}"#.to_owned());
    let mut served = Served::spawn(&["mcp"]);
    served.feed(&lines);
    let (responses, code) = served.finish();
    assert_eq!(code, Some(0), "the server stops cleanly at end of input");
    assert_eq!(responses.len(), lines.len(), "{responses:#?}");
    for (line, response) in lines.iter().zip(&responses) {
        let response: Value = serde_json::from_str(response)
            .unwrap_or_else(|e| panic!("not JSON ({e}) for {line}: {response}"));
        assert_eq!(response["jsonrpc"], "2.0", "for {line}: {response}");
        assert!(response.get("id").is_some(), "no id for {line}: {response}");
        assert!(
            response.get("result").is_some() != response.get("error").is_some(),
            "exactly one of result and error for {line}: {response}"
        );
        if let Some(error) = response.get("error") {
            assert!(
                error["code"].is_i64() && error["message"].is_string(),
                "{response}"
            );
        }
    }
    let last: Value = serde_json::from_str(responses.last().unwrap()).unwrap();
    assert_eq!(last["id"], 999);
    assert_eq!(last["result"]["isError"], false);
}

/// A notification — no `id` — is acted on and never answered: a write
/// sent as a notification lands, and the read that follows is the only
/// response.
#[test]
fn a_notification_is_acted_on_and_never_answered() {
    let mut served = Served::spawn(&["serve"]);
    served.feed(&[
        r#"{"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":65}}"#.to_owned(),
        r#"{"id":null,"method":"write","params":{"device":"mock-thermal-01","channel":"pump.duty","value":50}}"#.to_owned(),
        "   ".to_owned(),
        r#"{"id":1,"method":"read","params":{"device":"mock-thermal-01","channel":"bath.setpoint"}}"#.to_owned(),
        r#"{"id":2,"method":"read","params":{"device":"mock-thermal-01","channel":"pump.duty"}}"#.to_owned(),
    ]);
    let (responses, code) = served.finish();
    assert_eq!(code, Some(0));
    assert_eq!(responses.len(), 2, "{responses:#?}");
    let read: Value = serde_json::from_str(&responses[0]).unwrap();
    assert_eq!(read["id"], 1);
    assert_eq!(read["result"]["value"], 65, "the notification wrote");
    let read: Value = serde_json::from_str(&responses[1]).unwrap();
    assert_eq!(read["id"], 2);
    assert_eq!(read["result"]["value"], 50);

    // The same over MCP: a notification is acted on, never answered.
    let mut served = Served::spawn(&["mcp"]);
    served.feed(&[
        r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"mhs_write","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint","value":65}}}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint"}}}"#.to_owned(),
    ]);
    let (responses, code) = served.finish();
    assert_eq!(code, Some(0));
    assert_eq!(responses.len(), 1, "{responses:#?}");
    let read: Value = serde_json::from_str(&responses[0]).unwrap();
    assert_eq!(read["id"], 1);
    let sample: Value =
        serde_json::from_str(read["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(sample["value"], 65.0);
}

// ═══════════════════════════════════════════════════════════════════════
// 8. `--quiet` and the exit statuses
// ═══════════════════════════════════════════════════════════════════════

/// `--quiet` silences exactly the commands the help lists — those that
/// change the device — and nothing else: reads, dry runs, the suite and
/// scenarios still print, and a failure still goes to stderr.
#[test]
fn quiet_silences_only_what_changes_the_device_and_never_a_failure() {
    let code = code_file();
    for args in [
        vec!["--quiet", "write", "mock-thermal-01", "bath.setpoint", "65"],
        vec!["--quiet", "program", code.name()],
        vec!["--quiet", "abort", "mock-arm-01", "--reason", "red team"],
        vec!["--quiet", "grant", "mock-arm-01", "gripper.cmd"],
        vec!["--quiet", "release", "mock-arm-01", "gripper.cmd"],
        vec!["--quiet", "tick", "10"],
    ] {
        let output = run(&args);
        assert!(output.status.success(), "{args:?}: {:?}", stderr(&output));
        assert_eq!(stdout(&output), "", "{args:?}");
        assert_eq!(stderr(&output), "", "{args:?}");
    }
    for args in [
        vec!["--quiet", "discover"],
        vec!["--quiet", "manifest", "mock-arm-01"],
        vec!["--quiet", "read", "mock-thermal-01", "bath.temperature"],
        vec![
            "--quiet",
            "preflight",
            "mock-thermal-01",
            "bath.setpoint",
            "65",
        ],
    ] {
        let output = run(&args);
        assert!(output.status.success(), "{args:?}");
        assert!(!stdout(&output).is_empty(), "{args:?} still prints");
        json_out(&output);
    }
    let suite = run(&["--quiet", "conformance"]);
    assert!(suite.status.success());
    assert!(stdout(&suite).contains("17 passed, 0 failed, 0 skipped"));
    let scenario = run(&["--quiet", "run", "examples/incubator_loop.json"]);
    assert!(scenario.status.success());
    assert!(stdout(&scenario).contains("PASS"));

    // A failure is still reported.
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
    refused(&run(&["--quiet", "tick", "nan"]), "not_monotonic");
}

/// `--quiet` promises that "a failure still goes to stderr". A program that
/// did not complete is a failure — exit status 1 — but its only account is
/// the receipt on stdout, which `--quiet` silences: the script that asked
/// quietly learns that the program stopped, and nothing about why.
#[test]
fn a_quiet_program_that_did_not_complete_still_says_why_on_stderr() {
    let code = TempFile::new(
        "code-refused.json",
        r#"{"steps": [
            {"device": "mock-thermal-01", "channel": "pump.duty", "value": 50},
            {"device": "mock-thermal-01", "channel": "bath.setpoint", "value": 200.0}
        ]}"#,
    );
    let output = run(&["program", code.name()]);
    assert_eq!(output.status.code(), Some(1));
    let receipt = json_out(&output);
    assert_eq!(receipt["completed"], false);
    assert_eq!(receipt["accepted_steps"], 1);

    let quiet = run(&["--quiet", "program", code.name()]);
    assert_eq!(quiet.status.code(), Some(1));
    assert_eq!(stdout(&quiet), "");
    let said = stderr(&quiet);
    assert!(
        !said.is_empty() && serde_json::from_str::<Value>(said.trim()).is_ok(),
        "the refusal goes to stderr as one JSON object; got {said:?}"
    );
}

/// A code file that completes, for `--quiet`.
fn code_file() -> TempFile {
    TempFile::new(
        "code.json",
        r#"{"steps": [{"device": "mock-thermal-01", "channel": "pump.duty", "value": 50}]}"#,
    )
}

/// Exit statuses are exactly 0, 1 and 2, and each means one thing: 0 the
/// command did what was asked (one JSON document on stdout, or the
/// library's text); 1 the transport, a check or a file refused (nothing
/// on stdout, one JSON error object on stderr); 2 the command line does
/// not hold (nothing on stdout, an explanation on stderr).
#[test]
fn every_exit_status_is_0_1_or_2_and_every_error_is_one_json_object() {
    for args in [
        vec!["discover"],
        vec!["manifest", "mock-arm-01"],
        vec!["read", "mock-thermal-01", "bath.temperature"],
        vec!["--pretty", "read", "mock-thermal-01", "bath.temperature"],
        vec!["write", "mock-thermal-01", "bath.setpoint", "65.5"],
        vec!["preflight", "mock-arm-01", "gripper.cmd", "1"],
        vec!["grant", "mock-arm-01", "gripper.cmd"],
        vec!["release", "mock-arm-01", "gripper.cmd"],
        vec!["tick", "1.5"],
        vec!["abort", "mock-arm-01", "--reason", "red team"],
        vec!["--device", "examples/devices/thermal-bath.json", "discover"],
        vec!["--wire", BIN, "serve", "discover"],
    ] {
        let output = run(&args);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?}: {:?}",
            stderr(&output)
        );
        assert_eq!(stderr(&output), "", "{args:?}");
        json_out(&output);
    }
    // The text outputs end with a newline, as every JSON document does;
    // `run` ends with a newline too: `run_ends_its_report_with_a_newline`.
    for args in [
        vec!["conformance"],
        vec!["--version"],
        vec!["--help"],
        vec!["write", "--help"],
    ] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert_eq!(stderr(&output), "", "{args:?}");
        assert!(stdout(&output).ends_with('\n'), "{args:?}");
    }
    for (args, kind) in [
        (
            vec!["read", "no-such-device", "bath.temperature"],
            "unknown",
        ),
        (
            vec!["write", "mock-thermal-01", "bath.setpoint", "150"],
            "safety_violation",
        ),
        (
            vec!["write", "mock-arm-01", "gripper.cmd", "1"],
            "grant_required",
        ),
        (
            vec!["write", "mock-thermal-01", "bath.setpoint", "hot"],
            "bad_value",
        ),
        (vec!["tick", "nan"], "not_monotonic"),
        (
            vec!["--wire", "no-such-mhs-server-xyz", "discover"],
            "transport",
        ),
    ] {
        refused(&run(&args), kind);
    }
    for (args, needle) in [
        (vec![], "Usage:"),
        (vec!["frobnicate"], "unrecognized subcommand"),
        (vec!["--bogus", "discover"], "unexpected argument"),
        (vec!["read", "mock-thermal-01"], "<CHANNEL>"),
        (
            vec!["read", "mock-thermal-01", "bath.temperature", "extra"],
            "unexpected argument",
        ),
        (vec!["abort", "mock-arm-01"], "--reason"),
        (vec!["--mock", "--mock"], "cannot be used multiple times"),
    ] {
        usage(&run(&args), needle);
    }
}

// ═══════════════════════════════════════════════════════════════════════
// 9. The Python reference client
// ═══════════════════════════════════════════════════════════════════════

/// Run a Python snippet from the repository root with the binary's path
/// in `QUILT_MHS_BIN`; `None` when there is no `python3` to run it.
fn has_python() -> bool {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("python3 is not on PATH: skipping examples/python/mhs.py");
        return false;
    }
    true
}

fn python(snippet: &str) -> Option<Output> {
    if !has_python() {
        return None;
    }
    let mut command = Command::new("python3");
    command
        .current_dir(root())
        .env("QUILT_MHS_BIN", BIN)
        .arg("-c")
        .arg(snippet);
    Some(command.output().expect("python3 could be started"))
}

/// The reference client raises `MhsError` with the wire's kind for every
/// refusal: fault injection on a plain server, a string on a number
/// channel, a tagged value, an unknown device, a blank reason, and a
/// value outside the envelope.
#[test]
fn python_client_raises_the_wire_kind_for_every_refusal() {
    let Some(output) = python(
        r#"
import os, sys
sys.path.insert(0, "examples/python")
from mhs import Mhs, MhsError
m = Mhs([os.environ["QUILT_MHS_BIN"], "serve"])
try:
    def expect(label, fn, kind):
        try:
            fn()
        except MhsError as e:
            assert e.kind == kind, (label, e.kind, e.message)
            assert e.message, (label, "no message")
            return
        raise SystemExit(f"{label}: no error, expected {kind}")
    expect("disturb on a plain server",
           lambda: m._call("disturb", {"device": "mock-laser-01", "channel": "lock.state", "value": 2}),
           "forbidden")
    expect("a string on a number channel",
           lambda: m.write("mock-thermal-01", "bath.setpoint", "hot"), "bad_value")
    expect("a tagged value",
           lambda: m.write("mock-thermal-01", "bath.setpoint", {"Float": 65}), "bad_request")
    expect("an unknown device",
           lambda: m.read("no-such-device", "bath.temperature"), "unknown")
    expect("a blank reason", lambda: m.abort("mock-arm-01", "   "), "bad_value")
    expect("a value outside the envelope",
           lambda: m.write("mock-thermal-01", "bath.setpoint", 150), "safety_violation")
    expect("an unknown method", lambda: m._call("frob", {}), "method_not_found")
    expect("an extra parameter", lambda: m._call("discover", {"x": 1}), "bad_request")
    expect("a non-finite tick", lambda: m.poll(float("nan")), "not_monotonic")
    # Nothing of that reached the device.
    assert m.read("mock-laser-01", "lock.state")["value"] == 0.0
    assert m.read("mock-thermal-01", "bath.setpoint")["value"] == 22.0
    # And what the device accepts comes back as the sample it produced.
    assert m.write("mock-thermal-01", "bath.setpoint", 65)["value"] == 65
    assert m.write("mock-thermal-01", "bath.setpoint", 65.5)["value"] == 65.5
    assert m.poll(1) == 1.0
    print("ok")
finally:
    m.close()
"#,
    ) else {
        return;
    };
    assert!(
        output.status.success(),
        "stdout: {:?}\nstderr: {:?}",
        stdout(&output),
        stderr(&output)
    );
    assert_eq!(stdout(&output).trim(), "ok");
}

/// The client never takes a response for an answer to a request it did
/// not make: a server that answers with another id, or that closes the
/// pipe before answering, is a `transport` error, never a value.
#[test]
fn python_client_detects_a_response_that_answers_another_request() {
    let Some(output) = python(
        r#"
import os, sys, tempfile
sys.path.insert(0, "examples/python")
from mhs import Mhs, MhsError
with tempfile.TemporaryDirectory() as d:
    lying = os.path.join(d, "lying.py")
    with open(lying, "w") as f:
        f.write("import sys, json\n"
                "for line in sys.stdin:\n"
                "    req = json.loads(line)\n"
                "    print(json.dumps({'id': req['id'] + 100, 'ok': True, 'result': None}), flush=True)\n")
    m = Mhs([sys.executable, lying])
    try:
        result = m.discover()
        raise SystemExit(f"a response with another id was taken for the answer: {result!r}")
    except MhsError as e:
        assert e.kind == "transport", e.kind
    finally:
        m.close()
    dead = os.path.join(d, "dead.py")
    with open(dead, "w") as f:
        f.write("import sys\nsys.stdin.readline()\n")
    m = Mhs([sys.executable, dead])
    try:
        result = m.discover()
        raise SystemExit(f"a closed pipe was taken for an answer: {result!r}")
    except MhsError as e:
        assert e.kind == "transport", e.kind
    finally:
        m.close()
print("ok")
"#,
    ) else {
        return;
    };
    assert!(
        output.status.success(),
        "stdout: {:?}\nstderr: {:?}",
        stdout(&output),
        stderr(&output)
    );
    assert_eq!(stdout(&output).trim(), "ok");
}

/// A response that says `ok` and carries no `result` is not an answer:
/// the Rust clients refuse it as a transport fault, because returning
/// `None` for it would be indistinguishable from the `null` a grant or a
/// release legitimately returns.
#[test]
fn python_client_refuses_a_success_that_carries_no_result() {
    let Some(output) = python(
        r#"
import os, sys, tempfile
sys.path.insert(0, "examples/python")
from mhs import Mhs, MhsError
with tempfile.TemporaryDirectory() as d:
    silent = os.path.join(d, "silent.py")
    with open(silent, "w") as f:
        f.write("import sys, json\n"
                "for line in sys.stdin:\n"
                "    req = json.loads(line)\n"
                "    print(json.dumps({'id': req['id'], 'ok': True}), flush=True)\n")
    m = Mhs([sys.executable, silent])
    try:
        result = m.discover()
    except MhsError as e:
        assert e.kind == "transport", e.kind
    else:
        raise SystemExit(f"a success with no result came back as {result!r}")
    finally:
        m.close()
print("ok")
"#,
    ) else {
        return;
    };
    assert!(
        output.status.success(),
        "stdout: {:?}\nstderr: {:?}",
        stdout(&output),
        stderr(&output)
    );
    assert_eq!(stdout(&output).trim(), "ok");
}

/// The demo in `mhs.py` runs against a served lab: one JSON line per step,
/// six steps, the bath warm part of the way towards its setpoint, the
/// device latched at the end.
#[test]
fn python_demo_runs_against_a_served_lab() {
    if !has_python() {
        return;
    }
    let mut command = Command::new("python3");
    let output = command
        .current_dir(root())
        .arg(root().join("examples/python/mhs.py"))
        .arg("--serve-command")
        .arg(BIN)
        .arg("serve")
        .output()
        .expect("the demo could be started");
    assert!(
        output.status.success(),
        "stdout: {:?}\nstderr: {:?}",
        stdout(&output),
        stderr(&output)
    );
    let text = stdout(&output);
    assert!(text.ends_with('\n'), "{text:?}");
    let steps: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("each line is JSON"))
        .collect();
    let names: Vec<&str> = steps
        .iter()
        .map(|step| step["step"].as_str().expect("a step has a name"))
        .collect();
    assert_eq!(
        names,
        ["discover", "read", "write", "poll", "read", "abort"]
    );
    assert_eq!(steps[0]["result"], json!(SIX));
    assert_eq!(steps[1]["result"]["value"], 22.0);
    assert_eq!(steps[2]["result"]["value"], 65);
    assert_eq!(steps[3]["result"], 30.0);
    let after = steps[4]["result"]["value"].as_f64().expect("a number");
    assert!(
        (22.0..65.0).contains(&after),
        "30 s after the setpoint went to 65 the bath has warmed part of the way: {after}"
    );
    assert_eq!(steps[5]["result"]["latched"], true);
}
