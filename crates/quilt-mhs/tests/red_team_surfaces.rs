//! RED TEAM, round 2 — the lab substrate under attack: the wire protocol
//! (`mhs::wire`), JSON devices (`mhs::file`), the scenario runner
//! (`mhs::scenario`), the simulator (`mhs::sim`) and the eight examples.
//!
//! Every attack goes through the PUBLIC API only and asserts the CORRECT
//! behaviour, reasoned from the module docs and plain engineering sense.
//! Unprefixed tests pin behaviour that is correct today — they are the
//! evidence that the contract holds. Tests prefixed `x_` assert the correct
//! behaviour; every defect they found is fixed and pinned here. Each assertion message
//! names the hazard. None has been weakened to go green.
//!
//! Sections: 1 wire server, 2 `serve`, 3 wire client, 4 error fidelity,
//! 5 the examples over the wire, 6 device files, 7 scenario runner,
//! 8 the cookbook and its schema, 9 simulator, 10 the defects.

use quilt_mhs::controller::QuiltMhsAdapter;
use quilt_mhs::device::QuiltDeviceProfile;
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::file::{load_device, load_lab, parse_device, DeviceSpec, LagSpec};
use quilt_mhs::mhs::mock::{mock_thermal, MockMHS};
use quilt_mhs::mhs::scenario::{self, Scenario};
use quilt_mhs::mhs::sim::{Lab, SimDevice};
use quilt_mhs::mhs::types::*;
use quilt_mhs::mhs::wire::{
    serve, WireClient, WireErrorKind, WireServer, DISTURB_FORBIDDEN, MAX_LINE_BYTES,
};
use serde_json::{json, Value};
use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const ARM: &str = "mock-arm-01";
const THERMAL: &str = "mock-thermal-01";
const INCUBATOR: &str = "mock-incubator-01";
const MICRO: &str = "mock-microscope-01";
const LASER: &str = "mock-laser-01";
const PLATES: &str = "mock-plate-handler-01";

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

fn id(s: &str) -> DeviceId {
    s.to_string()
}

fn f(x: f64) -> MhsValue {
    MhsValue::Float(x)
}

fn repo(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative)
}

fn examples(relative: &str) -> PathBuf {
    repo("examples").join(relative)
}

fn run_json(json_text: &str) -> scenario::ScenarioReport {
    let s: Scenario = serde_json::from_str(json_text)
        .unwrap_or_else(|e| panic!("scenario does not parse: {e}\n{json_text}"));
    let mut adapter = scenario::adapter_for(s.transport).unwrap();
    scenario::run(&mut adapter, &s)
}

fn parse_err(json_text: &str) -> MhsError {
    serde_json::from_str::<Scenario>(json_text)
        .err()
        .map(MhsError::from)
        .expect("scenario must not parse")
}

// ──────────────────────────────────────────────────────────────────────
// An in-memory duplex for a live server on a background thread
// ──────────────────────────────────────────────────────────────────────

struct ChanWriter(Sender<Vec<u8>>);

struct ChanReader {
    rx: Receiver<Vec<u8>>,
    pending: VecDeque<u8>,
}

fn channel() -> (ChanWriter, ChanReader) {
    let (tx, rx) = std::sync::mpsc::channel();
    (
        ChanWriter(tx),
        ChanReader {
            rx,
            pending: VecDeque::new(),
        },
    )
}

impl Write for ChanWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .send(buf.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "reader hung up"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for ChanReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.pending.is_empty() {
            match self.rx.recv() {
                Ok(chunk) => self.pending.extend(chunk),
                // Every writer is gone: end of input, as on a closed socket.
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.pending.len());
        for slot in &mut out[..n] {
            *slot = self.pending.pop_front().unwrap();
        }
        Ok(n)
    }
}

type Wire = WireClient<BufReader<ChanReader>, ChanWriter>;

/// A fresh `client` served by [`serve`] on a background thread, and the
/// client end of the pipe. Dropping the client ends the server's input;
/// [`join`] then checks the loop finished cleanly.
fn spawn<C: MhsClient + Send + 'static>(
    client: C,
    allow_faults: bool,
) -> (Wire, JoinHandle<io::Result<()>>) {
    let (to_server, server_reads) = channel();
    let (server_writes, from_server) = channel();
    let handle = std::thread::spawn(move || {
        serve(
            &mut { client },
            BufReader::new(server_reads),
            server_writes,
            allow_faults,
        )
    });
    (
        WireClient::new(BufReader::new(from_server), to_server),
        handle,
    )
}

fn join(server: JoinHandle<io::Result<()>>) {
    server
        .join()
        .expect("the server thread panicked")
        .expect("serve ended on an io error");
}

// ──────────────────────────────────────────────────────────────────────
// What the server did with one line
// ──────────────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq)]
enum Seen {
    Nothing,
    Ok(u64),
    Failed {
        id: Option<u64>,
        kind: String,
        message: String,
    },
}

fn observe<C: MhsClient>(server: &mut WireServer<C>, line: &str) -> Seen {
    let Some(response) = server.handle_line(line) else {
        return Seen::Nothing;
    };
    let response: Value = serde_json::from_str(&response)
        .unwrap_or_else(|e| panic!("response is not JSON ({e}): {response}"));
    // "never both, never neither"
    assert!(
        response.get("result").is_some() ^ response.get("error").is_some(),
        "a response carries exactly one of result/error: {response}"
    );
    let got = match &response["id"] {
        Value::Null => None,
        v => Some(v.as_u64().unwrap_or_else(|| panic!("id is not a u64: {v}"))),
    };
    match response["ok"].as_bool() {
        Some(true) => Seen::Ok(got.expect("a success echoes an id")),
        Some(false) => Seen::Failed {
            id: got,
            kind: response["error"]["kind"].as_str().unwrap().to_string(),
            message: response["error"]["message"].as_str().unwrap().to_string(),
        },
        other => panic!("response has no boolean `ok` ({other:?}): {response}"),
    }
}

/// The line must be refused with `kind`, answering `id`, and its message
/// must carry every needle.
fn refused<C: MhsClient>(
    server: &mut WireServer<C>,
    line: &str,
    id: Option<u64>,
    kind: &str,
    needles: &[&str],
) {
    match observe(server, line) {
        Seen::Failed {
            id: got_id,
            kind: got_kind,
            message,
        } => {
            assert_eq!(got_id, id, "id for {line:.160}");
            assert_eq!(got_kind, kind, "kind for {line:.160}: {message}");
            for needle in needles {
                assert!(
                    message.contains(needle),
                    "message {message:?} for {line:.160} does not mention {needle:?}"
                );
            }
        }
        other => panic!("{line:.160}: expected {kind} for id {id:?}, got {other:?}"),
    }
}

fn bath_setpoint(server: &mut WireServer<MockMHS>) -> MhsValue {
    server
        .client_mut()
        .read(&id(THERMAL), "bath.setpoint")
        .unwrap()
        .value
}

// ═══════════════════════════════════════════════════════════════════════
// 1. The server: request abuse through `handle_line`
// ═══════════════════════════════════════════════════════════════════════

/// `id` is a u64 or null, nothing else. An id that cannot be echoed gets
/// `null` back, and — because the id is checked before the device is
/// called — a write carrying a bad id never reaches the device.
#[test]
fn wire_rejects_every_id_that_is_not_a_u64_or_null_without_touching_the_device() {
    let write = |id: &str| {
        format!(
            r#"{{"id":{id},"method":"write","params":{{"device":"mock-thermal-01","channel":"bath.setpoint","value":30.0}}}}"#
        )
    };
    let mut server = WireServer::new(MockMHS::new());
    for id in [
        "18446744073709551616", // 2^64: one past u64::MAX
        "-1",
        "-0.0",
        "1.0", // an integer spelled as a float is not an unsigned integer
        "1e2",
        "1e400",
        "\"1\"",
        "true",
        "[]",
        "{}",
    ] {
        let before = server.client_mut().journal.len();
        if id == "1e400" {
            // Not a JSON number serde_json will hold: the line is not JSON.
            refused(&mut server, &write(id), None, "bad_request", &["not JSON"]);
        } else {
            refused(&mut server, &write(id), None, "bad_request", &["`id`"]);
        }
        assert_eq!(
            bath_setpoint(&mut server),
            f(22.0),
            "id {id} reached the device"
        );
        assert_eq!(
            server.client_mut().journal.len(),
            before + 1,
            "id {id}: only the read above was journaled"
        );
    }
    // The extremes of the range are ids like any other, and 0 is a request.
    assert_eq!(
        observe(&mut server, &write("18446744073709551615")),
        Seen::Ok(u64::MAX)
    );
    assert_eq!(bath_setpoint(&mut server), f(30.0));
    assert_eq!(observe(&mut server, &write("0")), Seen::Ok(0));
}

/// Method names are exact: no trimming, no case folding. A name that is not
/// in the table is `method_not_found`, whoever spelled it.
#[test]
fn wire_method_names_are_matched_exactly() {
    let mut server = WireServer::new(MockMHS::new());
    for method in [
        "discover ",
        " discover",
        "Discover",
        "DISCOVER",
        "discover\\n",
        "discover\\u0000",
        "",
    ] {
        let line = format!(r#"{{"id":7,"method":"{method}"}}"#);
        refused(
            &mut server,
            &line,
            Some(7),
            "method_not_found",
            &["unknown method"],
        );
    }
    // JSON escapes are decoded before the name is matched: this IS discover.
    assert_eq!(
        observe(&mut server, r#"{"id":1,"method":"d\u0069scover"}"#),
        Seen::Ok(1)
    );
    // A notification with an unknown method is still silent.
    assert_eq!(
        observe(&mut server, r#"{"method":"discover "}"#),
        Seen::Nothing
    );
}

/// `params` is an object or absent. Every other shape is a `bad_request`
/// that echoes the id and names the shape it got.
#[test]
fn wire_params_must_be_an_object() {
    let mut server = WireServer::new(MockMHS::new());
    for params in ["null", "[]", "\"\"", "\"x\"", "5", "true"] {
        let line = format!(r#"{{"id":3,"method":"discover","params":{params}}}"#);
        refused(
            &mut server,
            &line,
            Some(3),
            "bad_request",
            &["`params` must be an object"],
        );
    }
    assert_eq!(
        observe(&mut server, r#"{"id":3,"method":"discover"}"#),
        Seen::Ok(3)
    );
}

/// A value is a scalar. An array or an object — nested however deep, or in
/// the tagged form the crate's own JSON uses — is a `bad_request` on every
/// method that takes a value, and nothing is stored.
#[test]
fn wire_values_that_are_not_scalars_never_reach_the_device() {
    let mut server = WireServer::with_faults(MockMHS::new());
    for value in [
        "[1]",
        "[]",
        "{\"Float\":1.0}",
        "{\"a\":{\"b\":[1,2]}}",
        "[[[[[[1]]]]]]",
        "{\"a\":1}",
    ] {
        let write = format!(
            r#"{{"id":1,"method":"write","params":{{"device":"mock-thermal-01","channel":"bath.setpoint","value":{value}}}}}"#
        );
        refused(
            &mut server,
            &write,
            Some(1),
            "bad_request",
            &["`value` is not a value"],
        );
        let disturb = format!(
            r#"{{"id":2,"method":"disturb","params":{{"device":"mock-laser-01","channel":"lock.state","value":{value}}}}}"#
        );
        refused(
            &mut server,
            &disturb,
            Some(2),
            "bad_request",
            &["`value` is not a value"],
        );
        let program = format!(
            r#"{{"id":3,"method":"run_program","params":{{"steps":[{{"device":"mock-thermal-01","channel":"pump.duty","value":50.0}},{{"device":"mock-thermal-01","channel":"pump.duty","value":{value}}}]}}}}"#
        );
        // The whole program is refused before its first step runs.
        refused(
            &mut server,
            &program,
            Some(3),
            "bad_request",
            &["`steps[1]`", "`value` is not a value"],
        );
        assert_eq!(bath_setpoint(&mut server), f(22.0));
        assert_eq!(
            server
                .client_mut()
                .read(&id(THERMAL), "pump.duty")
                .unwrap()
                .value,
            f(0.0),
            "a step of a refused program ran"
        );
        assert_eq!(
            server
                .client_mut()
                .read(&id(LASER), "lock.state")
                .unwrap()
                .value,
            f(0.0)
        );
    }
    // `null` IS a value: the device refuses it per channel, as a direct
    // call would — it is not a protocol error.
    refused(
        &mut server,
        r#"{"id":4,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":null}}"#,
        Some(4),
        "bad_value",
        &["got Null"],
    );
}

/// JSON has no spelling for infinity. A number too large for an f64 is
/// never stored and never becomes a clock tick, whichever side of the
/// protocol it enters.
#[test]
fn wire_numbers_beyond_f64_are_refused_and_never_stored() {
    let mut server = WireServer::new(MockMHS::new());
    for value in ["1e400", "-1e400", "1e309", "1e400.0"] {
        let write = format!(
            r#"{{"id":1,"method":"write","params":{{"device":"mock-thermal-01","channel":"bath.setpoint","value":{value}}}}}"#
        );
        refused(
            &mut server,
            &write,
            None,
            "bad_request",
            &["number out of range"],
        );
        assert_eq!(bath_setpoint(&mut server), f(22.0), "{value} was stored");
        let tick = format!(r#"{{"id":2,"method":"poll","params":{{"dt":{value}}}}}"#);
        match observe(&mut server, &tick) {
            Seen::Failed { kind, .. } if kind == "bad_request" || kind == "not_monotonic" => {}
            other => panic!("{value} as dt: {other:?}"),
        }
    }
    // The clock never moved.
    assert_eq!(server.client_mut().clock, 0.0);
    assert_eq!(
        observe(
            &mut server,
            r#"{"id":3,"method":"poll","params":{"dt":1.0}}"#
        ),
        Seen::Ok(3)
    );
}

/// A byte-order mark, a NUL, or a zero-width space is not whitespace and
/// not JSON: the line is refused, not "fixed up".
#[test]
fn wire_refuses_a_bom_a_nul_and_invisible_prefixes_rather_than_guessing() {
    let mut server = WireServer::new(MockMHS::new());
    let good = r#"{"id":1,"method":"discover","params":{}}"#;
    for line in [
        format!("\u{FEFF}{good}"),
        format!("\u{200B}{good}"),
        format!("{good}\u{0}"),
        "{\"id\":1,\u{0}\"method\":\"discover\"}".to_string(),
    ] {
        refused(&mut server, &line, None, "bad_request", &["not JSON"]);
    }
    // The same line without the prefix is fine: nothing stuck in the server.
    assert_eq!(observe(&mut server, good), Seen::Ok(1));
}

/// A JSON object with a repeated member is not ambiguous on this server:
/// the last occurrence is the one read, the same rule every JSON parser
/// the protocol targets applies, and the outcome is the same every time.
/// (The module doc should say so; today it is silent on repeats.)
#[test]
fn wire_repeated_members_are_read_deterministically_last_wins() {
    let mut server = WireServer::new(MockMHS::new());
    assert_eq!(
        observe(&mut server, r#"{"id":1,"id":2,"method":"discover"}"#),
        Seen::Ok(2)
    );
    refused(
        &mut server,
        r#"{"method":"discover","method":"nope","id":3}"#,
        Some(3),
        "method_not_found",
        &["`nope`"],
    );
    let base = r#"{"id":4,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","#;
    // Last wins: 250 is refused…
    refused(
        &mut server,
        &format!("{base}\"value\":30.0,\"value\":250.0}}}}"),
        Some(4),
        "safety_violation",
        &["Float(250.0)"],
    );
    assert_eq!(bath_setpoint(&mut server), f(22.0));
    // …and 30 lands.
    assert_eq!(
        observe(
            &mut server,
            &format!("{base}\"value\":250.0,\"value\":30.0}}}}")
        ),
        Seen::Ok(4)
    );
    assert_eq!(bath_setpoint(&mut server), f(30.0));
}

/// `handle_line` takes a line of any length. A value far past the server's
/// own line limit is refused by the device (it is a string on a number
/// channel) without a panic, and the server keeps answering.
#[test]
fn handle_line_takes_a_line_longer_than_the_serve_limit_without_flinching() {
    let mut server = WireServer::new(MockMHS::new());
    let huge = "x".repeat(MAX_LINE_BYTES + 1);
    let line = format!(
        r#"{{"id":1,"method":"write","params":{{"device":"mock-thermal-01","channel":"bath.setpoint","value":"{huge}"}}}}"#
    );
    let started = Instant::now();
    let response = server.handle_line(&line).unwrap();
    let echoed = response.len();
    refused(&mut server, &line, Some(1), "bad_value", &["got Str("]);
    // The refusal quotes the whole value twice (`message` and `detail`).
    eprintln!(
        "a {} MiB value drew a {} MiB bad_value response",
        line.len() >> 20,
        echoed >> 20
    );
    assert_eq!(bath_setpoint(&mut server), f(22.0));
    assert_eq!(
        observe(&mut server, r#"{"id":2,"method":"discover"}"#),
        Seen::Ok(2)
    );
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "a 16 MiB line took {:?}",
        started.elapsed()
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 2. `serve`: the loop
// ═══════════════════════════════════════════════════════════════════════

fn responses(output: &[u8]) -> Vec<Value> {
    std::str::from_utf8(output)
        .expect("responses are UTF-8")
        .lines()
        .map(|line| serde_json::from_str(line).expect("a response line"))
        .collect()
}

/// Every line may end in `\r\n`; a bare `\r` is not a line ending (the
/// protocol says lines end with `\n`).
#[test]
fn serve_accepts_crlf_on_every_line_and_a_bare_cr_is_not_a_line_ending() {
    let mut input = Vec::new();
    input.extend_from_slice(b"{\"id\":1,\"method\":\"discover\",\"params\":{}}\r\n");
    input.extend_from_slice(b"\r\n");
    input.extend_from_slice(b"{\"id\":2,\"method\":\"discover\",\"params\":{}}\r\n");
    let mut output = Vec::new();
    serve(&mut MockMHS::new(), Cursor::new(input), &mut output, false).unwrap();
    let lines = responses(&output);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(
        (lines[0]["id"].clone(), lines[1]["id"].clone()),
        (json!(1), json!(2))
    );

    // Two requests separated only by `\r` are ONE line, and not JSON.
    let input = b"{\"id\":1,\"method\":\"discover\"}\r{\"id\":2,\"method\":\"discover\"}\n";
    let mut output = Vec::new();
    serve(
        &mut MockMHS::new(),
        Cursor::new(input.to_vec()),
        &mut output,
        false,
    )
    .unwrap();
    let lines = responses(&output);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["error"]["kind"], "bad_request");
}

/// A reader that fails mid-line and a writer that refuses both end `serve`
/// with the io error — never a panic, never a busy loop.
struct FailsAfter {
    data: Cursor<Vec<u8>>,
    fail_at: usize,
}

impl Read for FailsAfter {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.data.position() as usize) >= self.fail_at {
            return Err(io::Error::other("read end broken"));
        }
        self.data.read(buf)
    }
}

impl BufRead for FailsAfter {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if (self.data.position() as usize) >= self.fail_at {
            return Err(io::Error::other("read end broken"));
        }
        self.data.fill_buf()
    }

    fn consume(&mut self, n: usize) {
        self.data.consume(n)
    }
}

struct RefusesWrites;

impl Write for RefusesWrites {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("write end broken"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("write end broken"))
    }
}

#[test]
fn serve_reports_io_errors_from_either_end_without_a_panic() {
    let e = serve(
        &mut MockMHS::new(),
        FailsAfter {
            data: Cursor::new(b"{\"id\":1,\"method\":\"discover\"}\n".to_vec()),
            fail_at: 10,
        },
        Vec::new(),
        false,
    )
    .unwrap_err();
    assert_eq!(e.to_string(), "read end broken");

    let e = serve(
        &mut MockMHS::new(),
        Cursor::new(b"{\"id\":1,\"method\":\"discover\"}\n".to_vec()),
        RefusesWrites,
        false,
    )
    .unwrap_err();
    assert_eq!(e.to_string(), "write end broken");

    // An oversized line whose discard hits an io error is reported too.
    let long = format!("{}\n", "x".repeat(MAX_LINE_BYTES + 10));
    let e = serve(
        &mut MockMHS::new(),
        FailsAfter {
            data: Cursor::new(long.into_bytes()),
            fail_at: MAX_LINE_BYTES + 5,
        },
        Vec::new(),
        false,
    )
    .unwrap_err();
    assert_eq!(e.to_string(), "read end broken");
}

/// The module doc promises "room for a program of roughly 150 000 steps"
/// under the line limit. The longest step the mock can spell, 150 000
/// times, must be served and run to completion.
#[test]
fn serve_runs_a_program_of_150_000_steps_within_the_line_limit() {
    let step =
        r#"{"device":"mock-plate-handler-01","channel":"pipette.volume_ul_target","value":200.0}"#;
    let mut steps = String::new();
    for i in 0..150_000 {
        if i > 0 {
            steps.push(',');
        }
        steps.push_str(step);
    }
    let line = format!(r#"{{"id":1,"method":"run_program","params":{{"steps":[{steps}]}}}}"#);
    assert!(
        line.len() > 11 * 1024 * 1024,
        "{} bytes: not the stress I meant",
        line.len()
    );
    assert!(line.len() <= MAX_LINE_BYTES, "{} bytes", line.len());

    let mut lab = MockMHS::new();
    lab.hold_grant(&id(PLATES), "pipette.volume_ul_target")
        .unwrap();
    let mut input = line.into_bytes();
    input.push(b'\n');
    input.extend_from_slice(b"{\"id\":2,\"method\":\"read\",\"params\":{\"device\":\"mock-plate-handler-01\",\"channel\":\"pipette.volume_ul_target\"}}\n");
    let mut output = Vec::new();
    let started = Instant::now();
    serve(&mut lab, Cursor::new(input), &mut output, false).unwrap();
    let lines = responses(&output);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["id"], 1, "{}", lines[0]);
    assert_eq!(
        lines[0]["result"],
        json!({"accepted_steps": 150_000, "completed": true, "abort_reason": null})
    );
    assert_eq!(lines[1]["result"]["value"], 200.0);
    eprintln!("150 000 steps served in {:?}", started.elapsed());
}

// ═══════════════════════════════════════════════════════════════════════
// 3. The client against a lying server
// ═══════════════════════════════════════════════════════════════════════

type Scripted = WireClient<Cursor<Vec<u8>>, Vec<u8>>;

fn exchange(script: &[u8]) -> MhsResult<Value> {
    let mut client = WireClient::new(Cursor::new(script.to_vec()), Vec::new());
    client.call("discover", json!({}))
}

fn transport(message: &str) -> MhsError {
    MhsError::Transport(message.to_string())
}

/// Every malformation of a response is a `Transport`, never a panic and
/// never a silently accepted value.
#[test]
fn client_refuses_malformed_responses_with_transport_errors() {
    let cases: Vec<(&[u8], MhsError)> = vec![
        (
            b"{\"id\":1,\"ok\":\"true\",\"result\":7}\n",
            transport("wire: response has no boolean `ok` member"),
        ),
        (
            b"{\"id\":1,\"ok\":1,\"result\":7}\n",
            transport("wire: response has no boolean `ok` member"),
        ),
        (
            b"{\"id\":1,\"ok\":null,\"result\":7}\n",
            transport("wire: response has no boolean `ok` member"),
        ),
        (
            b"{\"id\":1,\"id\":2,\"ok\":true,\"result\":7}\n",
            transport("wire: response id mismatch"),
        ),
        // A repeated member is read last-wins, as on the server: `ok` is false.
        (
            b"{\"id\":1,\"ok\":true,\"result\":7,\"ok\":false,\"error\":{\"message\":\"x\"}}\n",
            transport("x"),
        ),
        (
            b"{\"id\":1.0,\"ok\":true,\"result\":7}\n",
            transport("wire: response id mismatch"),
        ),
        (
            b"{\"id\":true,\"ok\":true,\"result\":7}\n",
            transport("wire: response id mismatch"),
        ),
        (b"null\n", transport("wire: response is not a JSON object")),
        (
            b"{\"id\":1,\"ok\":false,\"error\":\"NotMonotonic\"}\n",
            transport("wire: server returned an error without a message"),
        ),
        (
            b"{\"id\":1,\"ok\":true,\"error\":{\"kind\":\"x\",\"message\":\"m\"}}\n",
            transport("wire: response has no `result` member"),
        ),
    ];
    for (script, expected) in &cases {
        let got = exchange(script).unwrap_err();
        assert_eq!(
            got,
            *expected,
            "script {}",
            String::from_utf8_lossy(script).trim()
        );
    }
    // A byte-order mark is not stripped from a response either.
    assert_eq!(
        exchange("\u{FEFF}{\"id\":1,\"ok\":true,\"result\":7}\n".as_bytes()).unwrap_err(),
        transport("wire: response is not JSON: expected value at line 1 column 1")
    );
    // A `\r\n` response is accepted, as the server accepts `\r\n` requests.
    assert_eq!(
        exchange(b"{\"id\":1,\"ok\":true,\"result\":7}\r\n").unwrap(),
        json!(7)
    );
    // A repeated member is read last-wins: the second `result` is the value.
    assert_eq!(
        exchange(b"{\"id\":1,\"ok\":true,\"result\":null,\"result\":7}\n").unwrap(),
        json!(7)
    );
    // A response carrying both members is read by its `ok`.
    assert_eq!(
        exchange(b"{\"id\":1,\"ok\":true,\"result\":7,\"error\":{\"message\":\"x\"}}\n").unwrap(),
        json!(7)
    );
    assert_eq!(
        exchange(b"{\"id\":1,\"ok\":false,\"result\":7,\"error\":{\"message\":\"x\"}}\n")
            .unwrap_err(),
        transport("x")
    );
}

/// The client is stop-and-wait: one request, one response, the next
/// request only after. A server that answers twice leaves its second line
/// in the buffer, where the NEXT request reads it — and refuses it, because
/// it does not carry that request's id. A stale or unsolicited line is
/// never taken for an answer.
#[test]
fn client_is_stop_and_wait_and_never_takes_a_stale_or_unsolicited_line_as_its_answer() {
    let mut client = WireClient::new(
        Cursor::new(
            b"{\"id\":1,\"ok\":true,\"result\":1}\n{\"id\":1,\"ok\":true,\"result\":1}\n".to_vec(),
        ),
        Vec::new(),
    );
    assert_eq!(client.call("discover", json!({})).unwrap(), json!(1));
    // Request 2 reads the stale answer to request 1.
    assert_eq!(
        client.call("discover", json!({})).unwrap_err(),
        transport("wire: response id mismatch")
    );

    // An unsolicited line before any request is refused the same way.
    let mut client = WireClient::new(
        Cursor::new(b"{\"id\":99,\"ok\":true,\"result\":1}\n".to_vec()),
        Vec::new(),
    );
    assert_eq!(
        client.call("discover", json!({})).unwrap_err(),
        transport("wire: response id mismatch")
    );
}

/// `call` sends `params` as given; a server that refuses them is answered
/// with a Transport, not a panic.
#[test]
fn client_call_with_params_that_are_not_an_object_is_a_transport_error() {
    let (mut client, server) = spawn(MockMHS::new(), false);
    for params in [json!(null), json!([]), json!(5), json!("x")] {
        let e = client.call("discover", params.clone()).unwrap_err();
        assert!(
            matches!(&e, MhsError::Transport(m) if m.contains("`params` must be an object")),
            "{params}: {e:?}"
        );
    }
    // The ids stayed in step across the refused requests.
    assert_eq!(client.discover().unwrap().len(), 6);
    drop(client);
    join(server);
}

/// The client's `disturb` on a server without fault injection is a
/// `Transport` whose message says fault injection is the thing refused.
#[test]
fn client_disturb_on_a_server_without_faults_is_a_transport_error_that_names_fault_injection() {
    let (mut client, server) = spawn(MockMHS::new(), false);
    let e = client
        .disturb(&id(LASER), "lock.state", f(2.0))
        .unwrap_err();
    assert_eq!(e, transport(DISTURB_FORBIDDEN));
    assert!(
        DISTURB_FORBIDDEN.contains("fault injection"),
        "{DISTURB_FORBIDDEN}"
    );
    assert!(
        !DISTURB_FORBIDDEN.contains("not supported"),
        "the server must not claim the transport lacks the method"
    );
    // The device is untouched, and the connection still works.
    assert_eq!(client.read(&id(LASER), "lock.state").unwrap().value, f(0.0));
    assert_eq!(client.poll(1.0).unwrap(), 1.0);
    drop(client);
    join(server);
}

/// A program too long for the server's line limit is refused as a
/// `Transport` (the server cannot echo an id for a line it never parsed),
/// and the connection stays in step afterwards.
#[test]
fn client_program_past_the_server_line_limit_is_refused_and_the_connection_survives() {
    let (mut client, server) = spawn(MockMHS::new(), false);
    let steps: Vec<Command> = (0..300_000)
        .map(|_| Command {
            device: id(THERMAL),
            channel: "pump.duty".to_string(),
            value: f(1.0),
        })
        .collect();
    let e = client.run_program(steps).unwrap_err();
    assert!(matches!(e, MhsError::Transport(_)), "{e:?}");
    assert_eq!(
        client.read(&id(THERMAL), "pump.duty").unwrap().value,
        f(0.0),
        "part of the program ran"
    );
    assert_eq!(
        client.poll(1.0).unwrap(),
        1.0,
        "the connection is still in step"
    );
    assert_eq!(
        client
            .write(&id(THERMAL), "pump.duty", f(2.0))
            .unwrap()
            .value,
        f(2.0)
    );
    drop(client);
    join(server);
}

// ═══════════════════════════════════════════════════════════════════════
// 4. Error fidelity
// ═══════════════════════════════════════════════════════════════════════

/// Each of the seven `MhsError` variants, provoked on the mock, comes back
/// through a live wire as the same variant with the same payloads as the
/// direct call on an identical fresh lab.
type Provoke = fn(&mut dyn MhsClient) -> String;

#[test]
fn every_mhs_error_crosses_a_live_wire_as_the_same_variant_with_the_same_payloads() {
    let provocations: [(&str, Provoke); 7] = [
        ("unknown device", |c| {
            format!("{:?}", c.read(&id("mock-arm-99"), "joint1.target"))
        }),
        ("unknown channel", |c| {
            format!("{:?}", c.read(&id(THERMAL), "no.such.channel"))
        }),
        ("safety violation", |c| {
            format!("{:?}", c.write(&id(THERMAL), "bath.setpoint", f(250.0)))
        }),
        ("grant required", |c| {
            format!("{:?}", c.write(&id(ARM), "gripper.cmd", f(1.0)))
        }),
        ("bad value", |c| {
            format!(
                "{:?}",
                c.write(&id(MICRO), "camera.gain", MhsValue::Str("hot".into()))
            )
        }),
        ("aborted", |c| {
            c.abort(&id(INCUBATOR), "wire: estop").unwrap();
            format!("{:?}", c.write(&id(INCUBATOR), "chamber.setpoint", f(37.0)))
        }),
        ("not monotonic", |c| format!("{:?}", c.poll(f64::NAN))),
    ];
    for (what, provoke) in provocations {
        let direct = provoke(&mut MockMHS::new());
        let (mut client, server) = spawn(MockMHS::new(), false);
        let over_wire = provoke(&mut client);
        drop(client);
        join(server);
        assert!(
            direct.starts_with("Err("),
            "{what}: the provocation no longer provokes: {direct}"
        );
        assert_eq!(
            over_wire, direct,
            "{what}: the wire must answer what the direct call answers"
        );
    }
}

/// A transport whose every method fails with a given error.
#[derive(Clone)]
struct Refuses(MhsError);

impl MhsClient for Refuses {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        Err(self.0.clone())
    }
    fn manifest(&mut self, _: &DeviceId) -> MhsResult<DeviceManifest> {
        Err(self.0.clone())
    }
    fn read(&mut self, _: &DeviceId, _: &str) -> MhsResult<Sample> {
        Err(self.0.clone())
    }
    fn write(&mut self, _: &DeviceId, _: &str, _: MhsValue) -> MhsResult<Sample> {
        Err(self.0.clone())
    }
    fn run_program(&mut self, _: Vec<Command>) -> MhsResult<ProgramReceipt> {
        Err(self.0.clone())
    }
    fn abort(&mut self, _: &DeviceId, _: &str) -> MhsResult<AbortReceipt> {
        Err(self.0.clone())
    }
    fn hold_grant(&mut self, _: &DeviceId, _: &str) -> MhsResult<()> {
        Err(self.0.clone())
    }
    fn release_grant(&mut self, _: &DeviceId, _: &str) -> MhsResult<()> {
        Err(self.0.clone())
    }
    fn poll(&mut self, _: f64) -> MhsResult<f64> {
        Err(self.0.clone())
    }
    fn disturb(&mut self, _: &DeviceId, _: &str, _: MhsValue) -> MhsResult<Sample> {
        Err(self.0.clone())
    }
}

/// Payloads that stress JSON escaping and the `detail` encoding: newlines,
/// quotes, control characters, non-ASCII, a lone replacement character, an
/// empty string, and text that looks like a `detail` of its own.
fn nasty_variants() -> Vec<MhsError> {
    vec![
        MhsError::Unknown("dev:channel\n\"quoted\"\u{1}\u{7F}é 🙂 \u{FFFD}".into()),
        MhsError::Unknown(String::new()),
        MhsError::SafetyViolation(
            "d:c".into(),
            "{\"SafetyViolation\":[\"x\",\"y\"]} \\ \" \' \u{0}".into(),
        ),
        MhsError::GrantRequired("d:c is destructive\n\tsecond line".into()),
        MhsError::Aborted("operator: \"door open\"\n".into()),
        MhsError::BadValue("\u{0}".into()),
        MhsError::NotMonotonic,
        MhsError::Transport("io: broken pipe\n".into()),
    ]
}

/// Every method, every error variant: a `WireClient` gets back exactly the
/// error the server's client produced — variant and payloads — and the
/// JSON carries `kind`, `message` and `detail` as the module doc defines
/// them. This covers `Transport` and payload shapes the mock never emits.
type Call = fn(&mut Scripted) -> String;

#[test]
fn every_method_round_trips_every_error_variant_with_hostile_payloads() {
    let calls: [(&str, &str, Call); 10] = [
        (
            "discover",
            r#"{"id":1,"method":"discover","params":{}}"#,
            |c| format!("{:?}", c.discover()),
        ),
        (
            "manifest",
            r#"{"id":1,"method":"manifest","params":{"device":"d"}}"#,
            |c| format!("{:?}", c.manifest(&id("d"))),
        ),
        (
            "read",
            r#"{"id":1,"method":"read","params":{"device":"d","channel":"c"}}"#,
            |c| format!("{:?}", c.read(&id("d"), "c")),
        ),
        (
            "write",
            r#"{"id":1,"method":"write","params":{"device":"d","channel":"c","value":1}}"#,
            |c| format!("{:?}", c.write(&id("d"), "c", MhsValue::Int(1))),
        ),
        (
            "run_program",
            r#"{"id":1,"method":"run_program","params":{"steps":[{"device":"d","channel":"c","value":1}]}}"#,
            |c| {
                format!(
                    "{:?}",
                    c.run_program(vec![Command {
                        device: id("d"),
                        channel: "c".into(),
                        value: MhsValue::Int(1)
                    }])
                )
            },
        ),
        (
            "abort",
            r#"{"id":1,"method":"abort","params":{"device":"d","reason":"r"}}"#,
            |c| format!("{:?}", c.abort(&id("d"), "r")),
        ),
        (
            "hold_grant",
            r#"{"id":1,"method":"hold_grant","params":{"device":"d","channel":"c"}}"#,
            |c| format!("{:?}", c.hold_grant(&id("d"), "c")),
        ),
        (
            "release_grant",
            r#"{"id":1,"method":"release_grant","params":{"device":"d","channel":"c"}}"#,
            |c| format!("{:?}", c.release_grant(&id("d"), "c")),
        ),
        (
            "poll",
            r#"{"id":1,"method":"poll","params":{"dt":1.0}}"#,
            |c| format!("{:?}", c.poll(1.0)),
        ),
        (
            "disturb",
            r#"{"id":1,"method":"disturb","params":{"device":"d","channel":"c","value":1}}"#,
            |c| format!("{:?}", c.disturb(&id("d"), "c", MhsValue::Int(1))),
        ),
    ];
    for error in nasty_variants() {
        let kind = WireErrorKind::of(&error);
        for (method, request, call) in calls {
            let mut server = if method == "disturb" {
                WireServer::with_faults(Refuses(error.clone()))
            } else {
                WireServer::new(Refuses(error.clone()))
            };
            let line = server.handle_line(request).unwrap();
            let v: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(v["id"], 1, "{method}: {line}");
            assert_eq!(v["ok"], false, "{method}: {line}");
            assert_eq!(v["error"]["kind"], json!(kind.as_str()), "{method}: {line}");
            assert_eq!(
                v["error"]["message"],
                json!(error.to_string()),
                "{method}: {line}"
            );
            assert_eq!(
                v["error"]["detail"],
                serde_json::to_value(&error).unwrap(),
                "{method}: {line}"
            );
            // …and the client rebuilds the error from that line.
            let mut client: Scripted = WireClient::new(Cursor::new(line.into_bytes()), Vec::new());
            assert_eq!(
                call(&mut client),
                format!("{:?}", Err::<String, _>(error.clone())),
                "{method} carrying {error:?}"
            );
        }
    }
}

/// The `detail` spellings a non-Rust implementer has to produce, one per
/// variant: a bare string for the payload-less variant, a one-string
/// object for the others, a two-string array for `SafetyViolation`.
#[test]
fn the_detail_of_every_variant_has_the_documented_shape() {
    let cases = [
        (MhsError::Unknown("x".into()), json!({"Unknown": "x"})),
        (
            MhsError::SafetyViolation("d:c".into(), "why".into()),
            json!({"SafetyViolation": ["d:c", "why"]}),
        ),
        (
            MhsError::GrantRequired("x".into()),
            json!({"GrantRequired": "x"}),
        ),
        (MhsError::Aborted("x".into()), json!({"Aborted": "x"})),
        (MhsError::BadValue("x".into()), json!({"BadValue": "x"})),
        (MhsError::NotMonotonic, json!("NotMonotonic")),
        (MhsError::Transport("x".into()), json!({"Transport": "x"})),
    ];
    for (error, detail) in cases {
        assert_eq!(serde_json::to_value(&error).unwrap(), detail, "{error:?}");
    }
    // A protocol-level error carries Transport(message) and nothing else.
    let line = WireServer::new(MockMHS::new())
        .handle_line(r#"{"id":1,"method":"nope"}"#)
        .unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        v["error"]["detail"],
        json!({"Transport": "unknown method `nope`"})
    );
    assert_eq!(v["error"]["message"], "unknown method `nope`");
    assert_eq!(v["error"]["kind"], "method_not_found");
}

/// An abort reason with newlines and quotes is recorded verbatim over the
/// wire and comes back in the receipt.
#[test]
fn an_abort_reason_with_newlines_and_quotes_round_trips_verbatim() {
    let (mut client, server) = spawn(MockMHS::new(), false);
    let reason = "operator: \"door open\"\n\tsecond line \u{1} 🙂";
    let receipt = client.abort(&id(THERMAL), reason).unwrap();
    assert_eq!(receipt.reason, reason);
    let e = client
        .write(&id(THERMAL), "bath.setpoint", f(30.0))
        .unwrap_err();
    assert_eq!(e, MhsError::Aborted(reason.to_string()));
    drop(client);
    join(server);
}

// ═══════════════════════════════════════════════════════════════════════
// 5. The cookbook over the wire
// ═══════════════════════════════════════════════════════════════════════

fn cookbook_over_the_wire(name: &str) -> (scenario::ScenarioReport, scenario::ScenarioReport) {
    let path = examples(&format!("{name}.json"));
    let s = scenario::load(&path).unwrap();
    let direct = scenario::run_file(&path).unwrap();
    assert!(direct.passed, "{name}\n{direct}");
    let (client, server) = if s.transport == scenario::Transport::Mock {
        // The laser-lock scenario plays the world's part: faults on.
        spawn(MockMHS::new(), true)
    } else {
        spawn(QuiltDeviceProfile::demo("quilt-demo"), false)
    };
    let mut adapter = QuiltMhsAdapter::new(client);
    let over_wire = scenario::run(&mut adapter, &s);
    drop(adapter);
    join(server);
    (over_wire, direct)
}

/// "which is how the same file is replayed over the wire protocol": every
/// cookbook scenario passes, step for step, when its adapter talks to the
/// lab over a live pipe instead of in process.
#[test]
fn every_example_passes_over_the_wire_step_for_step() {
    for name in COOKBOOK {
        let (over_wire, direct) = cookbook_over_the_wire(name);
        assert!(over_wire.passed, "{name}\n{over_wire}");
        assert_eq!(over_wire.failed_at(), direct.failed_at(), "{name}");
        assert_eq!(over_wire.steps.len(), direct.steps.len(), "{name}");
        for (a, b) in over_wire.steps.iter().zip(&direct.steps) {
            assert_eq!(
                (a.index, a.op.as_str(), a.passed),
                (b.index, b.op.as_str(), b.passed),
                "{name}: {a:?} vs {b:?}"
            );
        }
    }
}

/// The module doc: "a call through the wire returns exactly what the same
/// call on the wrapped client returns". It does not: a `Float` with a full
/// mantissa comes back one ulp away from the device's value, because
/// `serde_json` is built without its `float_roundtrip` feature and the
/// client's parse of the server's (correct) digits is off by one. The
/// conformance suite does not print 17 significant digits, so its
/// differential test cannot see it.
#[test]
fn every_example_produces_the_identical_report_over_the_wire_and_in_process() {
    for name in COOKBOOK {
        let (over_wire, direct) = cookbook_over_the_wire(name);
        assert_eq!(over_wire, direct, "{name}: the wire changed the report");
    }
}

/// Both directions, on two thousand values: a `Float` written through a
/// `WireClient` must land on the device bit-for-bit, and a `Float` the
/// device holds must come back through a `WireClient` bit-for-bit.
#[test]
fn a_float_crosses_the_wire_bit_for_bit_in_both_directions() {
    // A deterministic stream of doubles in [0, 1000): full mantissas, the
    // shape a relaxed channel or a computed setpoint has.
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let x = ((seed >> 11) as f64 / (1u64 << 53) as f64) * 98.0;
        // Inside pump.duty's range, and never whole (a whole number is
        // spelled an Int on the wire — the documented spelling rule).
        if x.fract() == 0.0 {
            return x + 0.5;
        }
        x
    };
    let mut server = WireServer::new(MockMHS::new());
    let mut drifted_back = Vec::new();
    let mut drifted_there = Vec::new();
    for _ in 0..2_000 {
        let x = next();
        // The server's answer to a write of x, as a client decodes it.
        let line = server
            .handle_line(&format!(
                r#"{{"id":1,"method":"write","params":{{"device":"mock-thermal-01","channel":"pump.duty","value":{x}}}}}"#
            ))
            .unwrap();
        let mut client: Scripted =
            WireClient::new(Cursor::new(line.clone().into_bytes()), Vec::new());
        let decoded = client
            .write(&id(THERMAL), "pump.duty", MhsValue::Float(x))
            .unwrap_or_else(|e| panic!("x = {x:?} ({x}); server answered {line}; client: {e:?}"))
            .value;
        if decoded != MhsValue::Float(x) {
            drifted_back.push((x, decoded));
        }
        // …and what the server stored: its parse of the digits written.
        let stored = server
            .client_mut()
            .read(&id(THERMAL), "pump.duty")
            .unwrap()
            .value;
        if stored != MhsValue::Float(x) {
            drifted_there.push((x, stored));
        }
    }
    assert!(
        drifted_there.is_empty() && drifted_back.is_empty(),
        "{} of 2000 written values landed on the device as a different double (first: {:?}); \
         {} of 2000 readings came back as a different double (first: {:?})",
        drifted_there.len(),
        drifted_there.first(),
        drifted_back.len(),
        drifted_back.first()
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 6. Device files
// ═══════════════════════════════════════════════════════════════════════

fn bath_spec() -> Value {
    serde_json::to_value(DeviceSpec {
        manifest: mock_thermal(),
        state: [
            ("bath.temperature", json!(22.0)),
            ("bath.setpoint", json!(22.0)),
            ("pump.duty", json!(0.0)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect(),
        lag: vec![LagSpec {
            actual: "bath.temperature".into(),
            source: "bath.setpoint".into(),
            tau_s: 20.0,
        }],
    })
    .unwrap()
}

fn spec_err(v: &Value) -> MhsError {
    parse_device(&v.to_string()).unwrap_err()
}

/// A device file is not a scenario: a `$type` discriminator, or any other
/// unknown member, is refused rather than ignored.
#[test]
fn device_file_refuses_a_type_tag_and_every_other_unknown_member() {
    let mut v = bath_spec();
    v["$type"] = json!("Device");
    let e = spec_err(&v);
    assert!(
        matches!(&e, MhsError::Transport(s) if s.starts_with("json: ") && s.contains("unknown field `$type`") && s.contains("`lag`")),
        "{e:?}"
    );
    let mut v = bath_spec();
    v["lag"][0]["tau"] = json!(20.0);
    let e = spec_err(&v);
    assert!(
        matches!(&e, MhsError::Transport(s) if s.contains("unknown field `tau`")),
        "{e:?}"
    );
    let mut v = bath_spec();
    v["manifest"]["Channel"] = json!(1);
    let e = spec_err(&v);
    assert!(
        matches!(&e, MhsError::Transport(s) if s.contains("unknown field `Channel`")),
        "{e:?}"
    );
}

/// A state value is a scalar of the channel's kind; a nested container is
/// refused and named.
#[test]
fn device_file_refuses_nested_state_values() {
    for value in [
        json!({"v": 22.0}),
        json!([22.0]),
        json!({"Float": 22.0}),
        json!([[]]),
        json!({"a": {"b": 1}}),
    ] {
        let mut v = bath_spec();
        v["state"]["bath.setpoint"] = value.clone();
        let e = spec_err(&v);
        assert!(
            matches!(&e, MhsError::BadValue(s) if s.starts_with("state key 'bath.setpoint': ") && (s.contains("objects are not MHS values") || s.contains("arrays are not MHS values"))),
            "{value}: {e:?}"
        );
    }
}

/// `tau_s` is a finite positive number: zero, negative, non-finite, and
/// every non-number spelling are refused.
#[test]
fn device_file_refuses_every_tau_that_is_not_a_finite_positive_number() {
    for tau in [json!(0.0), json!(0), json!(-1.0), json!(-0.0)] {
        let mut v = bath_spec();
        v["lag"][0]["tau_s"] = tau;
        let e = spec_err(&v);
        assert!(
            matches!(&e, MhsError::BadValue(s) if s.starts_with("lag.tau_s must be a finite positive number")),
            "{e:?}"
        );
    }
    for (tau, needle) in [
        (json!("20"), "invalid type: string"),
        (json!(true), "invalid type: boolean"),
        (json!(null), "invalid type: null"),
        (json!([20.0]), "invalid type: sequence"),
    ] {
        let mut v = bath_spec();
        v["lag"][0]["tau_s"] = tau.clone();
        let e = spec_err(&v);
        assert!(
            matches!(&e, MhsError::Transport(s) if s.contains(needle)),
            "{tau}: {e:?}"
        );
    }
    // A JSON number too large for an f64 is not a number the file format
    // can hold.
    let text = bath_spec()
        .to_string()
        .replace("\"tau_s\":20.0", "\"tau_s\":1e400");
    let e = parse_device(&text).unwrap_err();
    assert!(
        matches!(e, MhsError::Transport(ref s) if s.contains("number out of range")),
        "{e:?}"
    );
}

/// A lag may name a writable channel as `actual` (the doc only requires a
/// declared number channel) — and the envelope still governs every command
/// to it afterwards.
#[test]
fn device_file_lag_on_a_writable_channel_is_accepted_and_the_envelope_still_holds() {
    let mut v = bath_spec();
    v["lag"][0]["actual"] = json!("pump.duty");
    v["lag"][0]["source"] = json!("bath.temperature");
    let mut lab = Lab::from_devices(vec![parse_device(&v.to_string()).unwrap()]).unwrap();
    // Physics moves the duty toward the temperature…
    lab.disturb(&id(THERMAL), "bath.temperature", f(80.0))
        .unwrap();
    lab.tick(20.0).unwrap();
    let duty = lab
        .read(&id(THERMAL), "pump.duty")
        .unwrap()
        .value
        .as_f64()
        .unwrap();
    assert!(duty > 20.0 && duty < 80.0, "pump.duty = {duty}");
    // …but a command past the limit is still refused.
    assert!(matches!(
        lab.write(&id(THERMAL), "pump.duty", f(250.0)),
        Err(MhsError::SafetyViolation(..))
    ));
}

/// A self-lag (`actual == source`) moves nothing: a channel with a value
/// keeps it, tick after tick.
#[test]
fn device_file_self_lag_is_a_no_op_for_a_valued_channel() {
    let mut v = bath_spec();
    v["lag"][0]["actual"] = json!("bath.setpoint");
    v["lag"][0]["source"] = json!("bath.setpoint");
    let mut lab = Lab::from_devices(vec![parse_device(&v.to_string()).unwrap()]).unwrap();
    lab.write(&id(THERMAL), "bath.setpoint", f(65.0)).unwrap();
    for _ in 0..5 {
        lab.tick(7.0).unwrap();
    }
    assert_eq!(
        lab.read(&id(THERMAL), "bath.setpoint").unwrap().value,
        f(65.0)
    );
}

/// `transport` must say something: empty or whitespace-only is an invalid
/// manifest and is refused before anything is served.
#[test]
fn device_file_refuses_a_blank_transport() {
    for transport in [json!(""), json!("   "), json!("\t\n")] {
        let mut v = bath_spec();
        v["manifest"]["transport"] = transport;
        let e = spec_err(&v);
        assert_eq!(
            e,
            MhsError::Transport("invalid manifest: transport is empty".into())
        );
    }
}

/// A byte-order mark is not JSON: the file is refused with serde's message
/// (naming line 1 column 1), never parsed as if the mark were whitespace.
#[test]
fn device_file_with_a_bom_is_refused_not_garbled() {
    let text = std::fs::read_to_string(examples("devices/thermal-bath.json")).unwrap();
    let e = parse_device(&format!("\u{FEFF}{text}")).unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(s) if s.starts_with("json: ") && s.contains("line 1 column 1")),
        "{e:?}"
    );
    // From disk, the error names the file.
    let dir = std::env::temp_dir().join(format!("quilt-mhs-red2-bom-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bom.json");
    std::fs::write(&path, format!("\u{FEFF}{text}")).unwrap();
    let e = load_device(&path).unwrap_err();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        matches!(&e, MhsError::Transport(s) if s.starts_with(&format!("{}: json: ", path.display()))),
        "{e:?}"
    );
    // …and the same text without the mark is the mock bath.
    parse_device(&text).unwrap();
}

/// Anything after the closing brace is refused: the loader never stops at
/// the first valid object.
#[test]
fn device_file_with_trailing_content_is_refused() {
    let text = bath_spec().to_string();
    for tail in [" {}", " null", " garbage", "\n{\"manifest\":{}}"] {
        let e = parse_device(&format!("{text}{tail}")).unwrap_err();
        assert!(
            matches!(&e, MhsError::Transport(s) if s.starts_with("json: ") && s.contains("trailing characters")),
            "{tail:?}: {e:?}"
        );
    }
}

/// A range is exactly two numbers.
#[test]
fn device_file_refuses_a_range_that_is_not_two_numbers() {
    for range in [
        json!([0.0, 1.0, 2.0]),
        json!([0.0]),
        json!([]),
        json!(["0", "1"]),
        json!([null, 1.0]),
        json!([0.0, null]),
        json!([[0.0], 1.0]),
        json!(0.0),
    ] {
        let mut v = bath_spec();
        v["manifest"]["writable"][1]["range"] = range.clone();
        let e = spec_err(&v);
        assert!(
            matches!(&e, MhsError::Transport(s) if s.starts_with("json: ")),
            "{range}: {e:?}"
        );
    }
    // A limit that is not an interval either.
    let mut v = bath_spec();
    v["manifest"]["safety"]["channel_limits"]["pump.duty"] = json!([100.0, 0.0]);
    let e = spec_err(&v);
    assert!(
        matches!(&e, MhsError::Transport(s) if s.starts_with("invalid manifest: ") && s.contains("pump.duty")),
        "{e:?}"
    );
}

/// The initial state is held to the kind rule only — a device may start
/// where physics left it, even outside the envelope. That is the
/// documented rule (`SimDevice::new`, step 3), and the first command to
/// such a channel still enforces the envelope.
#[test]
fn device_file_initial_state_outside_the_envelope_is_physics_and_commands_still_enforce() {
    let mut v = bath_spec();
    v["state"]["bath.temperature"] = json!(150.0); // a reading past the sensor's range
    v["state"]["bath.setpoint"] = json!(250.0); // a setpoint no command could produce
    let mut lab = Lab::from_devices(vec![parse_device(&v.to_string()).unwrap()]).unwrap();
    assert_eq!(
        lab.read(&id(THERMAL), "bath.setpoint").unwrap().value,
        f(250.0)
    );
    assert!(matches!(
        lab.write(&id(THERMAL), "bath.setpoint", f(251.0)),
        Err(MhsError::SafetyViolation(..))
    ));
    assert_eq!(
        lab.write(&id(THERMAL), "bath.setpoint", f(50.0))
            .unwrap()
            .value,
        f(50.0)
    );
}

/// A repeated member of the spec, of a lag pair or of the manifest is a
/// malformed file: the loader refuses it rather than silently keeping the
/// last one, the same way it refuses an unknown member.
#[test]
fn device_file_refuses_a_repeated_struct_member() {
    let text = std::fs::read_to_string(examples("devices/thermal-bath.json")).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    let body = text.trim_end().trim_end_matches('}');
    for (repeated, needle) in [
        (format!("{body},\"manifest\":{}}}", v["manifest"]), r#"duplicate key "manifest""#),
        (format!("{body},\"state\":{{\"bath.setpoint\":5.0}}}}"), r#"duplicate key "state""#),
        (format!("{body},\"lag\":[{{\"actual\":\"bath.setpoint\",\"source\":\"bath.temperature\",\"tau_s\":1.0}}]}}"), r#"duplicate key "lag""#),
    ] {
        let e = parse_device(&repeated).unwrap_err();
        assert!(matches!(&e, MhsError::Transport(s) if s.starts_with("json: ") && s.contains(needle)), "{e:?}");
    }
    let dup_tau = format!(
        r#"{{"manifest":{},"lag":[{{"actual":"bath.temperature","source":"bath.setpoint","tau_s":20.0,"tau_s":5.0}}]}}"#,
        v["manifest"]
    );
    let e = parse_device(&dup_tau).unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(s) if s.contains("duplicate key \"tau_s\"")),
        "{e:?}"
    );
}

/// Two files describing one `device_id` are refused naming the second
/// file — also when the two files are different files.
#[test]
fn load_lab_refuses_two_files_for_one_device_naming_the_second() {
    let dir = std::env::temp_dir().join(format!("quilt-mhs-red2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let text = std::fs::read_to_string(examples("devices/thermal-bath.json")).unwrap();
    let second = dir.join("bath-again.json");
    std::fs::write(&second, &text).unwrap();
    let first = examples("devices/thermal-bath.json");
    let e = load_lab(&[
        first.clone(),
        examples("devices/laser.json"),
        second.clone(),
    ])
    .unwrap_err();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        e,
        MhsError::BadValue(format!(
            "{}: duplicate device id 'mock-thermal-01'",
            second.display()
        ))
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 7. The scenario runner
// ═══════════════════════════════════════════════════════════════════════

/// The file vocabulary is closed and case-sensitive: ops, transports,
/// error kinds (the seven `MhsError` kinds, not the wire's protocol kinds),
/// and no member may repeat.
#[test]
fn scenario_file_vocabulary_is_closed_case_sensitive_and_repeat_free() {
    let cases = [
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"TICK","dt":1.0}]}"#,
            "unknown variant `TICK`",
        ),
        (
            r#"{"$type":"Scenario","name":"x","transport":"Mock","steps":[]}"#,
            "unknown variant `Mock`, expected `mock` or `quilt_demo`",
        ),
        (
            r#"{"$type":"Scenario","name":"x","transport":"quilt-demo","steps":[]}"#,
            "unknown variant `quilt-demo`",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"view","cell":"c","expect":{"error":"bad_request"}}]}"#,
            "unknown variant `bad_request`",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"view","cell":"c","expect":{"error":"forbidden"}}]}"#,
            "unknown variant `forbidden`",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"tick","dt":1.0,"dt":2.0}]}"#,
            "duplicate field `dt`",
        ),
        (
            r#"{"$type":"Scenario","name":"x","name":"y","steps":[]}"#,
            "duplicate field `name`",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"view","cell":"c","expect":{"eq":1},"expect":{"gte":0}}]}"#,
            "duplicate field `expect`",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"tick","dt":1.0,"expect":{"gte":0}}]}"#,
            "unknown field `expect`",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"disturb","device":"d","channel":"c","value":1,"expect":{"error":"unknown"}}]}"#,
            "unknown field `expect`",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"view","cell":"c","expect":{"near":[1.0,0.1,0.5]}}]}"#,
            "`near` takes [target, tolerance]",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"view","cell":"c","expect":{"near":[1.0,-0.1]}}]}"#,
            "tolerance may not be negative",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"view","cell":"c","expect":{"near":"close"}}]}"#,
            "`near` takes [target, tolerance]",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"view","cell":"c","expect":{"near":[1.0,"0.1"]}}]}"#,
            "`near tolerance` must be a finite number",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"view","cell":"c","expect":{"gte":"5"}}]}"#,
            "`gte` must be a finite number",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"view","cell":"c","expect":{"gte":1e400}}]}"#,
            "number out of range",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":"view","cell":"c","expect":{"error":"unknown","lte":1}}]}"#,
            "exactly one key",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"op":5}]}"#,
            "invalid type: integer",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[{"cell":"c"}]}"#,
            "missing field `op`",
        ),
        (
            r#"{"$type":"Scenario","name":"x","steps":[5]}"#,
            "invalid type: integer",
        ),
    ];
    for (text, needle) in cases {
        let e = parse_err(text);
        let shown = e.to_string();
        assert!(
            shown.contains(needle),
            "{text}\n  -> {shown}\n  expected it to mention {needle:?}"
        );
    }
}

/// An `error` expectation on a step that succeeds is a failure, whichever
/// kind it names — including `transport`.
#[test]
fn scenario_error_expectation_on_a_step_that_succeeds_fails() {
    for kind in ["transport", "unknown", "not_monotonic", "bad_value"] {
        let report = run_json(&format!(
            r#"{{
              "$type": "Scenario", "name": "nothing fails here",
              "steps": [
                {{ "op": "bind_device", "cell": "pump", "device": "mock-thermal-01", "channel": "pump.duty" }},
                {{ "op": "effect", "cell": "pump", "value": 50.0, "expect": {{"error": "{kind}"}} }}
              ]
            }}"#
        ));
        assert!(!report.passed, "{kind}: {report}");
        assert_eq!(report.failed_at(), Some(1));
        assert!(
            report.steps[1].detail.starts_with(&format!(
                "expected the step to fail with {kind}, but it succeeded and produced Float(50.0)"
            )),
            "{}",
            report.steps[1].detail
        );
        // …and a tick, which produces no value, is no different.
    }
    let report = run_json(
        r#"{"$type":"Scenario","name":"a tick succeeds","steps":[{"op":"tick","dt":1.0}]}"#,
    );
    assert!(report.passed, "{report}");
}

/// `disturb` on a transport that cannot inject faults fails the step and
/// says why, naming A-15 — and nothing after it runs.
#[test]
fn scenario_disturb_on_the_demo_sheet_fails_with_the_fault_injection_explanation() {
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "no physics on a live sheet", "transport": "quilt_demo",
          "steps": [
            { "op": "bind_device", "cell": "depth", "device": "quilt-demo", "channel": "bilge.depth" },
            { "op": "disturb", "device": "quilt-demo", "channel": "bilge.depth", "value": 1.5 },
            { "op": "view", "cell": "depth", "expect": {"eq": 1.5} }
          ]
        }"#,
    );
    assert!(!report.passed, "{report}");
    assert_eq!(report.failed_at(), Some(1));
    let detail = &report.steps[1].detail;
    assert!(
        detail.starts_with(
            "transport: transport failure: fault injection is not supported on this transport"
        ),
        "{detail}"
    );
    assert!(
        detail.contains("cannot inject faults") && detail.contains("A-15"),
        "{detail}"
    );
    assert_eq!(report.steps[2].detail, "not run (stopped at step 1)");
    // The sheet was not touched: a second run reads the undisturbed value.
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "untouched", "transport": "quilt_demo",
          "steps": [
            { "op": "bind_device", "cell": "depth", "device": "quilt-demo", "channel": "bilge.depth" },
            { "op": "view", "cell": "depth", "expect": {"near": [0.12, 0.0001]} }
          ]
        }"#,
    );
    assert!(report.passed, "{report}");
}

/// `dt` must advance the clock: zero and negative are `not_monotonic` on
/// both transports, and the clock stays where it was.
#[test]
fn scenario_tick_that_does_not_advance_is_not_monotonic_on_both_transports() {
    for transport in ["mock", "quilt_demo"] {
        for dt in ["0.0", "0", "-1.0", "-0.0"] {
            let report = run_json(&format!(
                r#"{{
                  "$type": "Scenario", "name": "time stands still", "transport": "{transport}",
                  "steps": [ {{ "op": "tick", "dt": 5.0 }}, {{ "op": "tick", "dt": {dt} }} ]
                }}"#
            ));
            assert!(!report.passed, "{transport} dt={dt}: {report}");
            assert_eq!(report.failed_at(), Some(1), "{transport} dt={dt}");
            assert_eq!(
                report.steps[1].detail, "not_monotonic: clock only advances",
                "{transport} dt={dt}"
            );
        }
    }
}

/// A view of a cell that was never bound fails with `unknown`; an effect
/// on a VIEW cell (bound to a readable-only channel) is refused and never
/// reaches the device.
#[test]
fn scenario_view_of_an_unbound_cell_and_effect_on_a_view_cell_fail() {
    let report = run_json(
        r#"{"$type":"Scenario","name":"no such cell","steps":[{"op":"view","cell":"ghost"}]}"#,
    );
    assert!(!report.passed);
    assert_eq!(report.failed_at(), Some(0));
    assert!(
        report.steps[0].detail.starts_with("unknown: "),
        "{}",
        report.steps[0].detail
    );
    assert!(
        report.steps[0].detail.contains("ghost"),
        "{}",
        report.steps[0].detail
    );

    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "a sensor takes no effects",
          "steps": [
            { "op": "bind_device", "cell": "temp", "device": "mock-thermal-01", "channel": "bath.temperature" },
            { "op": "effect", "cell": "temp", "value": 30.0 }
          ]
        }"#,
    );
    assert!(!report.passed, "{report}");
    assert_eq!(report.failed_at(), Some(1));
    assert!(
        report.steps[1]
            .detail
            .starts_with("bad_value: bad value: 'temp' is bound to a read-only channel"),
        "{}",
        report.steps[1].detail
    );
    // Stated as an expectation, the same refusal is a fact worth testing.
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "a sensor takes no effects",
          "steps": [
            { "op": "bind_device", "cell": "temp", "device": "mock-thermal-01", "channel": "bath.temperature" },
            { "op": "effect", "cell": "temp", "value": 30.0, "expect": {"error": "bad_value"} },
            { "op": "view", "cell": "temp", "expect": {"near": [22.0, 0.001]} }
          ]
        }"#,
    );
    assert!(report.passed, "{report}");
}

/// A scenario of ten thousand steps finishes quickly — in the shape that
/// makes the adapter's rollback bookkeeping do the most work: thousands of
/// local cells, then thousands of effects, each of which has to be
/// undoable.
#[test]
fn scenario_of_ten_thousand_steps_finishes_quickly() {
    let mut steps: Vec<String> = Vec::new();
    for i in 0..2_500 {
        steps.push(format!(
            r#"{{ "op": "bind", "cell": "local{i}", "value": {i} }}"#
        ));
    }
    steps.push(r#"{ "op": "bind_device", "cell": "pump", "device": "mock-thermal-01", "channel": "pump.duty" }"#.into());
    for i in 0..2_500 {
        steps.push(format!(
            r#"{{ "op": "effect", "cell": "pump", "value": {}.0 }}"#,
            i % 100
        ));
        steps.push(format!(
            r#"{{ "op": "view", "cell": "local{i}", "expect": {{"eq": {i}}} }}"#
        ));
        steps.push(r#"{ "op": "tick", "dt": 0.1 }"#.into());
    }
    steps.push(r#"{ "op": "view", "cell": "pump", "expect": {"gte": 0.0} }"#.into());
    let text = format!(
        r#"{{"$type":"Scenario","name":"wide","steps":[{}]}}"#,
        steps.join(",")
    );
    assert_eq!(steps.len(), 10_002);
    let started = Instant::now();
    let report = run_json(&text);
    let took = started.elapsed();
    eprintln!("10 002 steps took {took:?}");
    assert!(report.passed, "{report}");
    assert!(
        took < Duration::from_secs(30),
        "10 002 in-memory steps took {took:?}; the runner or the adapter is doing super-linear work"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 8. The cookbook and its schema
// ═══════════════════════════════════════════════════════════════════════

/// Every example passes through `run_file` — and passes again, in the
/// same process, run twice in a row and in reverse order, with identical
/// reports: no state leaks between runs.
#[test]
fn every_example_passes_twice_in_the_same_process_with_identical_reports() {
    let mut first = Vec::new();
    for name in COOKBOOK {
        let path = examples(&format!("{name}.json"));
        let a = scenario::run_file(&path).unwrap();
        let b = scenario::run_file(&path).unwrap();
        assert!(a.passed, "{name}\n{a}");
        assert_eq!(a, b, "{name}: the second run of the same file differs");
        first.push((name, a));
    }
    for (name, report) in first.iter().rev() {
        let again = scenario::run_file(&examples(&format!("{name}.json"))).unwrap();
        assert_eq!(&again, report, "{name}: running after the others differs");
    }
}

// A JSON-Schema checker for exactly the keywords the committed scenario
// schema uses, written over `serde_json` alone (no `jsonschema` crate is
// available to this test).

fn resolve<'a>(root: &'a Value, reference: &str) -> &'a Value {
    let mut at = root;
    for part in reference.trim_start_matches("#/").split('/') {
        at = &at[part];
    }
    at
}

fn type_ok(expected: &str, instance: &Value) -> bool {
    match expected {
        "object" => instance.is_object(),
        "array" => instance.is_array(),
        "string" => instance.is_string(),
        "boolean" => instance.is_boolean(),
        "null" => instance.is_null(),
        "number" => instance.is_number(),
        "integer" => instance.as_u64().is_some() || instance.as_i64().is_some(),
        other => panic!("checker does not know type {other}"),
    }
}

fn check(schema: &Value, root: &Value, instance: &Value, path: &str, errors: &mut Vec<String>) {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        return check(resolve(root, reference), root, instance, path, errors);
    }
    if let Some(all) = schema.get("allOf").and_then(Value::as_array) {
        for part in all {
            check(part, root, instance, path, errors);
        }
    }
    match schema.get("type") {
        Some(Value::String(t)) => {
            if !type_ok(t, instance) {
                errors.push(format!("{path}: expected {t}, got {instance}"));
            }
        }
        Some(Value::Array(types))
            if !types.iter().any(|t| type_ok(t.as_str().unwrap(), instance)) =>
        {
            errors.push(format!("{path}: expected one of {types:?}, got {instance}"));
        }
        _ => {}
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
        if !allowed.contains(instance) {
            errors.push(format!("{path}: {instance} is not one of {allowed:?}"));
        }
    }
    if let Some(object) = instance.as_object() {
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for key in required {
                let key = key.as_str().unwrap();
                if !object.contains_key(key) {
                    errors.push(format!("{path}: missing required `{key}`"));
                }
            }
        }
        let properties = schema.get("properties").and_then(Value::as_object);
        match schema.get("additionalProperties") {
            Some(Value::Bool(false)) => {
                for key in object.keys() {
                    if properties.map(|p| !p.contains_key(key)).unwrap_or(true) {
                        errors.push(format!("{path}: unknown field `{key}`"));
                    }
                }
            }
            Some(Value::Object(_)) | Some(Value::String(_)) => {
                panic!("{path}: checker does not know schema-valued additionalProperties")
            }
            _ => {}
        }
        for (key, cmp) in [
            ("minProperties", std::cmp::Ordering::Less),
            ("maxProperties", std::cmp::Ordering::Greater),
        ] {
            if let Some(n) = schema.get(key).and_then(Value::as_u64) {
                let order = (object.len() as u64).cmp(&n);
                if order == cmp {
                    errors.push(format!(
                        "{path}: {} has {} properties, {key} is {n}",
                        path,
                        object.len()
                    ));
                }
            }
        }
        if let Some(properties) = properties {
            for (key, value) in object {
                if let Some(sub) = properties.get(key) {
                    check(sub, root, value, &format!("{path}.{key}"), errors);
                }
            }
        }
    }
    if let Some(array) = instance.as_array() {
        if let Some(items) = schema.get("items") {
            for (i, value) in array.iter().enumerate() {
                check(items, root, value, &format!("{path}[{i}]"), errors);
            }
        }
        for (key, cmp) in [
            ("minItems", std::cmp::Ordering::Less),
            ("maxItems", std::cmp::Ordering::Greater),
        ] {
            if let Some(n) = schema.get(key).and_then(Value::as_u64) {
                let order = (array.len() as u64).cmp(&n);
                if order == cmp {
                    errors.push(format!(
                        "{path}: {} has {} items, {key} is {n}",
                        path,
                        array.len()
                    ));
                }
            }
        }
    }
    if let Some(one) = schema.get("oneOf").and_then(Value::as_array) {
        let matching: Vec<usize> = one
            .iter()
            .enumerate()
            .filter(|(_, variant)| {
                let mut sub = Vec::new();
                check(variant, root, instance, path, &mut sub);
                sub.is_empty()
            })
            .map(|(i, _)| i)
            .collect();
        if matching.len() != 1 {
            let why: Vec<String> = one
                .iter()
                .enumerate()
                .map(|(i, variant)| {
                    let mut sub = Vec::new();
                    check(variant, root, instance, path, &mut sub);
                    format!("variant {i}: {}", sub.join("; "))
                })
                .collect();
            errors.push(format!(
                "{path}: matches {matching:?} of oneOf, expected exactly one — {}",
                why.join(" | ")
            ));
        }
    }
    if let Some(any) = schema.get("anyOf").and_then(Value::as_array) {
        let why: Vec<String> = any
            .iter()
            .map(|variant| {
                let mut sub = Vec::new();
                check(variant, root, instance, path, &mut sub);
                sub.join("; ")
            })
            .collect();
        if why.iter().all(|w| !w.is_empty()) {
            errors.push(format!(
                "{path}: matches none of anyOf — {}",
                why.join(" | ")
            ));
        }
    }
}

fn scenario_schema() -> Value {
    serde_json::from_str(
        &std::fs::read_to_string(repo("schemas/mhs-scenario.schema.json"))
            .expect("the scenario schema is committed"),
    )
    .unwrap()
}

fn schema_errors(schema: &Value, instance: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    check(schema, schema, instance, "$", &mut errors);
    errors
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Every example validates against the committed schema — checked with a
/// keyword-by-keyword checker, which is first shown to refuse what the
/// schema forbids. The schema is closed at the root, at every step
/// variant and at an expectation.
#[test]
fn every_example_validates_against_the_committed_schema_and_the_schema_is_closed() {
    let schema = scenario_schema();
    assert_eq!(schema["additionalProperties"], Value::Bool(false), "root");
    let variants = schema["definitions"]["Step"]["oneOf"].as_array().unwrap();
    assert_eq!(variants.len(), 11);
    for variant in variants {
        assert_eq!(
            variant["additionalProperties"],
            Value::Bool(false),
            "step variant {}",
            variant["properties"]["op"]["enum"][0]
        );
    }
    assert_eq!(
        schema["definitions"]["Expect"]["additionalProperties"],
        Value::Bool(false)
    );
    assert_eq!(
        schema["definitions"]["ProgramStep"]["additionalProperties"],
        Value::Bool(false)
    );

    // The checker refuses what the schema forbids.
    let cli = read_json(&examples("cli_session.json"));
    assert!(
        schema_errors(&schema, &cli).is_empty(),
        "{:?}",
        schema_errors(&schema, &cli)
    );
    let broken: Vec<(Value, &str)> = vec![
        (
            {
                let mut v = cli.clone();
                v["colour"] = json!("red");
                v
            },
            "unknown field `colour`",
        ),
        (
            {
                let mut v = cli.clone();
                v["$type"] = json!("Program");
                v
            },
            "matches [] of oneOf",
        ),
        (
            {
                let mut v = cli.clone();
                v.as_object_mut().unwrap().remove("name");
                v
            },
            "missing required `name`",
        ),
        (
            {
                let mut v = cli.clone();
                v["steps"][0]["op"] = json!("frobnicate");
                v
            },
            "oneOf",
        ),
        (
            {
                let mut v = cli.clone();
                v["steps"][0]["hands"] = json!(7);
                v
            },
            "[0]",
        ),
        (
            {
                let mut v = cli.clone();
                v["steps"][0]["extra"] = json!(1);
                v
            },
            "unknown field `extra`",
        ),
        (
            {
                let mut v = cli.clone();
                v["steps"][7]["expect"] = json!({"gte": 1, "lte": 2});
                v
            },
            "maxProperties",
        ),
        (
            {
                let mut v = cli.clone();
                v["steps"][7]["expect"] = json!({"near": [1.0]});
                v
            },
            "minItems",
        ),
        (
            {
                let mut v = cli.clone();
                v["steps"][7]["expect"] = json!({"about": 1});
                v
            },
            "unknown field `about`",
        ),
        (
            {
                let mut v = cli.clone();
                v["transport"] = json!("Mock");
                v
            },
            "\"Mock\" is not one of",
        ),
        (
            {
                let mut v = cli.clone();
                v["steps"][6]["dt"] = json!("1");
                v
            },
            "expected number",
        ),
    ];
    for (instance, needle) in broken {
        let errors = schema_errors(&schema, &instance);
        assert!(
            errors.iter().any(|e| e.contains(needle)),
            "expected an error mentioning {needle:?}, got {errors:?} for {instance}"
        );
    }

    // …and accepts every example as committed.
    for name in COOKBOOK {
        let errors = schema_errors(&schema, &read_json(&examples(&format!("{name}.json"))));
        assert!(errors.is_empty(), "{name}: {errors:?}");
    }
    // The committed file is the schema the live type generates.
    let generated = serde_json::to_value(schemars::schema_for!(Scenario)).unwrap();
    assert_eq!(
        schema, generated,
        "schemas/mhs-scenario.schema.json drifted from the Scenario type"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// 9. The simulator
// ═══════════════════════════════════════════════════════════════════════

/// An `Int` is a number: every number channel takes it, keeps it as an
/// `Int`, and the envelope compares it exactly.
#[test]
fn sim_accepts_an_int_on_a_number_channel_and_keeps_it_an_int() {
    let dev = SimDevice::new(
        mock_thermal(),
        [("bath.setpoint", MhsValue::Int(22))]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
    .unwrap();
    assert_eq!(dev.value("bath.setpoint"), Some(&MhsValue::Int(22)));
    assert_eq!(
        dev.enforce("bath.setpoint", &MhsValue::Int(100), 0.0, false),
        Ok(())
    );
    assert_eq!(
        dev.enforce("bath.setpoint", &MhsValue::Int(101), 0.0, false),
        Err(MhsError::SafetyViolation(
            "mock-thermal-01:bath.setpoint".into(),
            "value Int(101) outside declared range (0.0, 100.0)".into()
        ))
    );
}

/// A lab of a thousand devices discovers them in id order and steps every
/// one of them.
#[test]
fn sim_hosts_a_thousand_devices_and_steps_them_all() {
    let devices: Vec<SimDevice> = (0..1_000)
        .map(|i| {
            let mut manifest = mock_thermal();
            manifest.device_id = format!("mock-thermal-{i:04}");
            SimDevice::new(
                manifest,
                [("bath.setpoint", f(22.0)), ("bath.temperature", f(22.0))]
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect(),
            )
            .unwrap()
            .with_lag("bath.temperature", "bath.setpoint", 20.0)
            .unwrap()
        })
        .collect();
    let started = Instant::now();
    let mut lab = Lab::from_devices(devices).unwrap();
    assert_eq!(lab.discover().unwrap().len(), 1_000);
    assert_eq!(lab.discover().unwrap()[0], "mock-thermal-0000");
    assert_eq!(lab.discover().unwrap()[999], "mock-thermal-0999");
    lab.write(&id("mock-thermal-0500"), "bath.setpoint", f(80.0))
        .unwrap();
    assert_eq!(lab.tick(20.0).unwrap(), 20.0);
    let temp = lab
        .read(&id("mock-thermal-0500"), "bath.temperature")
        .unwrap()
        .value
        .as_f64()
        .unwrap();
    assert!(
        (temp - (22.0 + 58.0 * (1.0 - (-1.0f64).exp()))).abs() < 1e-9,
        "{temp}"
    );
    assert_eq!(
        lab.read(&id("mock-thermal-0000"), "bath.temperature")
            .unwrap()
            .value,
        f(22.0)
    );
    eprintln!(
        "a thousand devices built and stepped in {:?}",
        started.elapsed()
    );
    // One id too many is still refused.
    let mut again = mock_thermal();
    again.device_id = "mock-thermal-0000".into();
    assert!(matches!(
        lab.add_device(SimDevice::new(again, BTreeMap::new()).unwrap()),
        Err(MhsError::BadValue(_))
    ));
}

/// However large the step, every channel of every device stays finite:
/// the relaxation is a convex combination of two finite numbers.
#[test]
fn sim_step_with_a_huge_dt_leaves_every_channel_finite() {
    let mut lab = MockMHS::new();
    lab.write(&id(THERMAL), "bath.setpoint", f(100.0)).unwrap();
    assert_eq!(
        lab.tick(1e300).unwrap(),
        1e300,
        "a finite sum is a finite tick"
    );
    let device = lab.device_mut(&id(THERMAL)).unwrap();
    for dt in [1e10, 1e100, 1e308, f64::MAX] {
        device.step(dt);
        for channel in ["bath.temperature", "bath.setpoint", "pump.duty"] {
            let v = device.value(channel).and_then(MhsValue::as_f64).unwrap();
            assert!(v.is_finite(), "{channel} = {v} after step({dt})");
        }
    }
    assert_eq!(
        device.value("bath.temperature"),
        Some(&f(100.0)),
        "the bath reached its setpoint"
    );
}

/// A tick whose sum would overflow the clock is refused and leaves the
/// clock exactly where it was.
#[test]
fn sim_refuses_a_tick_that_overflows_the_clock() {
    let mut lab = MockMHS::new();
    lab.tick(1e308).unwrap();
    assert_eq!(lab.tick(1e308), Err(MhsError::NotMonotonic));
    assert_eq!(lab.clock, 1e308);
    assert_eq!(lab.tick(f64::MAX), Err(MhsError::NotMonotonic));
    assert_eq!(lab.clock, 1e308);
}

// ═══════════════════════════════════════════════════════════════════════
// 10. Defects — correct behaviour asserted, failing today
// ═══════════════════════════════════════════════════════════════════════

/// The loader refuses a repeated *field* (serde does that for it) but not a
/// repeated *key* inside `state`, `channel_limits` or `max_write_rate_hz`:
/// the last spelling silently wins. A file that says `bath.setpoint` is
/// limited to `[1.0, 2.0]` and then to `[0.0, 100.0]` is accepted, and the
/// device enforces `[0.0, 100.0]` — whichever limit happened to come last
/// in the text. `validate()` refuses a channel listed twice for exactly
/// this reason ("two entries for one name can carry two different
/// ranges"); a duplicated limit key is the same mistake in another
/// spelling, and must be refused the same way.
#[test]
fn device_file_refuses_a_repeated_key_inside_state_and_the_envelope_tables() {
    let text = std::fs::read_to_string(examples("devices/thermal-bath.json")).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    let manifest = v["manifest"].to_string();
    let cases = [
        (
            format!(
                r#"{{"manifest":{manifest},"state":{{"bath.setpoint":5.0,"bath.setpoint":250.0}}}}"#
            ),
            "state",
        ),
        (
            format!(r#"{{"manifest":{manifest},"state":{{"pump.duty":0.0,"pump.duty":null}}}}"#),
            "state",
        ),
        (
            format!(
                r#"{{"manifest":{}}}"#,
                inject_after_open_brace(
                    &manifest,
                    "channel_limits",
                    "\"bath.setpoint\":[1.0,2.0],"
                )
            ),
            "channel_limits",
        ),
        (
            format!(
                r#"{{"manifest":{}}}"#,
                inject_after_open_brace(
                    &manifest,
                    "max_write_rate_hz",
                    "\"pump.duty\":1.0,\"pump.duty\":2.0"
                )
            ),
            "max_write_rate_hz",
        ),
    ];
    for (json_text, table) in cases {
        let outcome = parse_device(&json_text);
        assert!(
            matches!(&outcome, Err(MhsError::Transport(s)) if s.starts_with("json: ") && s.contains("duplicate")),
            "{table}: a repeated key was accepted silently: {:?}",
            outcome.map(|d| (
                d.value("bath.setpoint").cloned(),
                d.value("pump.duty").cloned(),
                d.manifest().safety.clone()
            ))
        );
    }
}

/// A reader that counts what the client consumed.
struct Counting<R> {
    inner: R,
    consumed: Rc<Cell<u64>>,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.consumed.set(self.consumed.get() + n as u64);
        Ok(n)
    }
}

impl<R: BufRead> BufRead for Counting<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.inner.fill_buf()
    }

    fn consume(&mut self, n: usize) {
        self.consumed.set(self.consumed.get() + n as u64);
        self.inner.consume(n)
    }
}

/// The server refuses a line past `MAX_LINE_BYTES` "so a client that never
/// sends a newline cannot make the server buffer without bound". The
/// client has no such bound: a server that never sends a newline makes the
/// client read until memory ends. A protocol limit is a property of the
/// protocol, not of one end; the client must stop at the same bound and
/// report a `Transport`.
#[test]
fn client_stops_reading_a_response_line_past_the_protocol_limit() {
    let consumed = Rc::new(Cell::new(0u64));
    // 32 MiB with no newline: far past the limit, small enough to be safe
    // while the defect exists.
    let flood = vec![b'x'; 32 * 1024 * 1024];
    let mut client = WireClient::new(
        Counting {
            inner: BufReader::with_capacity(8192, Cursor::new(flood)),
            consumed: Rc::clone(&consumed),
        },
        Vec::new(),
    );
    let e = client.call("discover", json!({})).unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(m) if m.contains("longer than")),
        "a 32 MiB response line must be refused as too long, got {e:?}"
    );
    assert!(
        consumed.get() <= MAX_LINE_BYTES as u64 + 1 + 8192,
        "the client buffered {} bytes of a response line it should have refused at {MAX_LINE_BYTES}",
        consumed.get()
    );
}

/// `Lab::tick` refuses a step whose sum is not finite ("an infinite clock
/// poisons every later timestamp"). The demo sheet does not: two finite
/// ticks of 1e308 s put `inf` on its clock, and every later sample carries
/// it — over the wire, as a `t` the client cannot decode. The scenario
/// runner treats both transports alike, so the same rule must hold on both.
#[test]
fn a_tick_that_overflows_the_demo_sheet_clock_is_refused_like_a_lab_tick() {
    let mut sheet = QuiltDeviceProfile::demo("quilt-demo");
    sheet.poll(1e308).unwrap();
    let second = sheet.poll(1e308);
    assert_eq!(second, Err(MhsError::NotMonotonic), "the sum is not finite");
    assert!(
        sheet.sheet.clock.is_finite(),
        "clock = {}",
        sheet.sheet.clock
    );

    // …through the scenario runner, on the transport the cookbook uses.
    let report = run_json(
        r#"{
          "$type": "Scenario", "name": "the end of time", "transport": "quilt_demo",
          "steps": [
            { "op": "tick", "dt": 1e308 },
            { "op": "tick", "dt": 1e308 }
          ]
        }"#,
    );
    assert!(!report.passed, "{report}");
    assert_eq!(report.failed_at(), Some(1), "{report}");
    assert_eq!(
        report.steps[1].detail, "not_monotonic: clock only advances",
        "{report}"
    );
}

/// "NaN is never a reading": every input path refuses a non-finite value.
/// The dynamics are the one path that can produce one from finite inputs —
/// a lagging channel and its source at opposite extremes make `goal - cur`
/// overflow, and the next tick stores `inf`, then `NaN`. Once stored it
/// crosses the wire as `null`: a temperature that silently reads "no
/// value".
#[test]
fn sim_dynamics_never_store_a_non_finite_channel_value() {
    let mut lab = MockMHS::new();
    lab.disturb(&id(THERMAL), "bath.temperature", f(-1e308))
        .unwrap();
    lab.disturb(&id(THERMAL), "bath.setpoint", f(1e308))
        .unwrap();
    for _ in 0..3 {
        lab.tick(1.0).unwrap();
        for (channel, value) in [
            (
                "bath.temperature",
                lab.read(&id(THERMAL), "bath.temperature").unwrap().value,
            ),
            (
                "bath.setpoint",
                lab.read(&id(THERMAL), "bath.setpoint").unwrap().value,
            ),
        ] {
            assert!(
                value.as_f64().map(|v| v.is_finite()).unwrap_or(true),
                "after a tick, {channel} holds {value:?}: the simulator produced a non-finite reading from finite inputs"
            );
        }
    }
}

/// `examples/microscope_scan.json` says "the mock has no camera model
/// behind camera.intensity (it reads null until the world sets it)". The
/// mock ships `camera.intensity` at 1200 counts, so the description is
/// false: either the state or the sentence is wrong, and the cookbook's
/// rule is that its descriptions are honest.
#[test]
fn microscope_scan_description_matches_the_fixed_camera_reading() {
    let mut lab = MockMHS::new();
    let value = lab.read(&id(MICRO), "camera.intensity").unwrap().value;
    // The mock ships a fixed reading and the example says so.
    assert_eq!(
        value,
        MhsValue::Float(1200.0),
        "a fresh lab reads {value:?}"
    );
    let text = std::fs::read_to_string(examples("microscope_scan.json")).unwrap();
    assert!(
        text.contains("1200"),
        "the example must state the fixed reading"
    );
    assert!(
        !text.contains("reads null"),
        "the example must not claim a null reading"
    );
}

/// Insert `extra` right after the `{` that follows `"key":`, whatever
/// whitespace sits between (serde_json's compact output has none).
fn inject_after_open_brace(text: &str, key: &str, extra: &str) -> String {
    let i = text
        .find(&format!("\"{key}\":"))
        .unwrap_or_else(|| panic!("no \"{key}\": in the manifest text"));
    let mut j = i + key.len() + 3;
    while text[j..].starts_with(' ') {
        j += 1;
    }
    assert_eq!(&text[j..j + 1], "{", "the table must open with a brace");
    format!("{}{}{}", &text[..=j], extra, &text[j + 1..])
}
