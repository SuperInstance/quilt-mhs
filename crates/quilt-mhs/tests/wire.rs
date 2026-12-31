//! The wire protocol (`mhs::wire`), proven three ways. **Differentially**:
//! the conformance suite run over a `WireClient` on a background server
//! produces exactly the report it produces against `MockMHS` directly,
//! every check and every detail string. **By error round trip**: each of
//! the seven `MhsError` kinds provoked through the wire comes back as the
//! variant with the payloads the direct call returns. **By abuse**: a
//! server fed garbage answers `bad_request` and never panics; a client
//! facing a dead, closed or lying connection reports a transport fault,
//! never a hang, a panic or a wrong value.

use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::conformance::{all_pass, report, run_conformance};
use quilt_mhs::mhs::mock::MockMHS;
use quilt_mhs::mhs::types::*;
use quilt_mhs::mhs::wire::{
    serve, WireClient, WireError, WireErrorKind, WireServer, MAX_LINE_BYTES,
};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Cursor, ErrorKind, Read, Write};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

const ARM: &str = "mock-arm-01";
const THERMAL: &str = "mock-thermal-01";
const INCUBATOR: &str = "mock-incubator-01";
const MICROSCOPE: &str = "mock-microscope-01";
const LASER: &str = "mock-laser-01";

fn id(name: &str) -> DeviceId {
    name.to_string()
}

fn cmd(device: &str, channel: &str, value: f64) -> Command {
    Command {
        device: id(device),
        channel: channel.to_string(),
        value: MhsValue::Float(value),
    }
}

// ──────────────────────────────────────────────────────────────────────
// An in-memory duplex: two ends, each reading what the other writes
// ──────────────────────────────────────────────────────────────────────

/// Everything a one-way pipe holds, shared by its two ends.
#[derive(Default)]
struct Flow {
    /// Bytes written and not yet read.
    pending: VecDeque<u8>,
    /// An end was dropped. A reader drains what is left and then sees end
    /// of input; a writer is refused.
    hung_up: bool,
}

#[derive(Default)]
struct Pipe {
    flow: Mutex<Flow>,
    /// Woken whenever bytes arrive or an end hangs up.
    changed: Condvar,
}

fn poisoned<T>(_: PoisonError<T>) -> io::Error {
    io::Error::other("duplex mutex poisoned")
}

/// The write end of a pipe.
struct PipeWriter(Arc<Pipe>);

/// The read end of a pipe. `read` blocks until bytes arrive or the writer
/// hangs up — what a socket does, so the wire code under test sees real
/// blocking reads rather than a queue that is empty for a moment.
struct PipeReader(Arc<Pipe>);

fn pipe() -> (PipeWriter, PipeReader) {
    let pipe = Arc::new(Pipe::default());
    (PipeWriter(Arc::clone(&pipe)), PipeReader(pipe))
}

fn hang_up(pipe: &Pipe) {
    // A panic elsewhere in the test must not keep the other end waiting
    // forever: the flag is all that matters, so take the guard regardless.
    let mut flow = pipe.flow.lock().unwrap_or_else(PoisonError::into_inner);
    flow.hung_up = true;
    pipe.changed.notify_all();
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut flow = self.0.flow.lock().map_err(poisoned)?;
        if flow.hung_up {
            return Err(io::Error::new(
                ErrorKind::BrokenPipe,
                "duplex: reader hung up",
            ));
        }
        flow.pending.extend(buf);
        self.0.changed.notify_all();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for PipeWriter {
    fn drop(&mut self) {
        hang_up(&self.0);
    }
}

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut flow = self.0.flow.lock().map_err(poisoned)?;
        while flow.pending.is_empty() && !flow.hung_up {
            flow = self.0.changed.wait(flow).map_err(poisoned)?;
        }
        let n = buf.len().min(flow.pending.len());
        for slot in &mut buf[..n] {
            *slot = flow.pending.pop_front().unwrap_or(0);
        }
        Ok(n)
    }
}

impl Drop for PipeReader {
    fn drop(&mut self) {
        hang_up(&self.0);
    }
}

/// One end of an in-memory duplex stream.
struct Duplex {
    rx: PipeReader,
    tx: PipeWriter,
}

impl Duplex {
    /// Two connected ends: what one `write`s the other `read`s.
    fn pair() -> (Duplex, Duplex) {
        let (a_to_b, b_reads) = pipe();
        let (b_to_a, a_reads) = pipe();
        (
            Duplex {
                rx: a_reads,
                tx: a_to_b,
            },
            Duplex {
                rx: b_reads,
                tx: b_to_a,
            },
        )
    }
}

impl Read for Duplex {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.rx.read(buf)
    }
}

impl Write for Duplex {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tx.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tx.flush()
    }
}

type Client = WireClient<BufReader<PipeReader>, PipeWriter>;

/// A fresh `MockMHS` served by [`serve`] on a background thread, and the
/// client end of the pipe to it. Dropping the client ends the server's
/// input; [`stop`] then checks that it finished cleanly.
fn spawn_server(allow_faults: bool) -> (Client, JoinHandle<io::Result<()>>) {
    let (mine, theirs) = Duplex::pair();
    let Duplex { rx, tx } = theirs;
    let server =
        thread::spawn(move || serve(&mut MockMHS::new(), BufReader::new(rx), tx, allow_faults));
    let Duplex { rx, tx } = mine;
    (WireClient::new(BufReader::new(rx), tx), server)
}

fn stop(client: Client, server: JoinHandle<io::Result<()>>) {
    drop(client);
    server
        .join()
        .expect("the server thread panicked")
        .expect("serve ended on an io error");
}

/// A writer that keeps everything it is given, so a test can read back
/// the exact bytes a client put on the wire.
struct Recording(Rc<RefCell<Vec<u8>>>);

impl Write for Recording {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A writer whose end is closed.
struct ClosedWriter;

impl Write for ClosedWriter {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(ErrorKind::BrokenPipe, "write end closed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::new(ErrorKind::BrokenPipe, "write end closed"))
    }
}

/// A reader that fails rather than ends.
struct BrokenReader;

impl Read for BrokenReader {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("read end broken"))
    }
}

impl BufRead for BrokenReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        Err(io::Error::other("read end broken"))
    }

    fn consume(&mut self, _: usize) {}
}

// ──────────────────────────────────────────────────────────────────────
// 1. Differential conformance
// ──────────────────────────────────────────────────────────────────────

#[test]
fn conformance_over_the_wire_is_identical_to_direct() {
    let direct = run_conformance(&mut MockMHS::new());

    let (mut client, server) = spawn_server(false);
    let wire = run_conformance(&mut client);
    stop(client, server);

    assert!(all_pass(&wire), "{}", report(&wire));
    // Every check, every detail string — the floats, the error texts,
    // the receipt reasons, the timestamps — exactly as against the mock.
    assert_eq!(wire, direct, "{}", report(&wire));
    assert_eq!(report(&wire), report(&direct));
}

// ──────────────────────────────────────────────────────────────────────
// 2. Error round trip
// ──────────────────────────────────────────────────────────────────────

fn same<T: PartialEq + std::fmt::Debug>(what: &str, wire: MhsResult<T>, direct: MhsResult<T>) {
    assert_eq!(
        wire, direct,
        "{what}: the wire must answer exactly what the direct call answers"
    );
}

#[test]
fn every_device_error_round_trips_with_its_payloads() {
    let (mut client, server) = spawn_server(false);
    let mut direct = MockMHS::new();

    // Unknown — the payload is the bare device id for a missing device,
    // and `device:channel` for a missing channel.
    let wire = client.write(&id("mock-arm-99"), "joint1.target", MhsValue::Float(5.0));
    assert!(matches!(&wire, Err(MhsError::Unknown(_))), "{wire:?}");
    same(
        "write to a device that does not exist",
        wire,
        direct.write(&id("mock-arm-99"), "joint1.target", MhsValue::Float(5.0)),
    );
    let wire = client.read(&id(THERMAL), "no.such.channel");
    assert!(matches!(&wire, Err(MhsError::Unknown(_))), "{wire:?}");
    same(
        "read of a channel that does not exist",
        wire,
        direct.read(&id(THERMAL), "no.such.channel"),
    );

    // SafetyViolation — both payload strings: which channel, which limit.
    let wire = client.write(&id(THERMAL), "bath.setpoint", MhsValue::Float(250.0));
    assert!(
        matches!(&wire, Err(MhsError::SafetyViolation(..))),
        "{wire:?}"
    );
    same(
        "out-of-range write",
        wire,
        direct.write(&id(THERMAL), "bath.setpoint", MhsValue::Float(250.0)),
    );

    // GrantRequired — a destructive channel with no grant held.
    let wire = client.write(&id(ARM), "gripper.cmd", MhsValue::Float(1.0));
    assert!(matches!(&wire, Err(MhsError::GrantRequired(_))), "{wire:?}");
    same(
        "destructive write without a grant",
        wire,
        direct.write(&id(ARM), "gripper.cmd", MhsValue::Float(1.0)),
    );

    // BadValue — a string where a number belongs, on a device that is
    // not latched (the latch is checked before the value).
    let wire = client.write(&id(MICROSCOPE), "camera.gain", MhsValue::Str("hot".into()));
    assert!(matches!(&wire, Err(MhsError::BadValue(_))), "{wire:?}");
    same(
        "string written to a numeric channel",
        wire,
        direct.write(&id(MICROSCOPE), "camera.gain", MhsValue::Str("hot".into())),
    );

    // Aborted — the latch carries the operator's reason verbatim.
    same(
        "abort",
        client.abort(&id(INCUBATOR), "wire: estop"),
        direct.abort(&id(INCUBATOR), "wire: estop"),
    );
    let wire = client.write(&id(INCUBATOR), "chamber.setpoint", MhsValue::Float(37.0));
    assert!(
        matches!(&wire, Err(MhsError::Aborted(r)) if r == "wire: estop"),
        "{wire:?}"
    );
    same(
        "write after abort",
        wire,
        direct.write(&id(INCUBATOR), "chamber.setpoint", MhsValue::Float(37.0)),
    );

    // NotMonotonic — no payload, and the tick never reaches the clock.
    for dt in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0] {
        let wire = client.poll(dt);
        assert_eq!(wire, Err(MhsError::NotMonotonic), "poll({dt})");
        same("non-finite or non-positive tick", wire, direct.poll(dt));
    }
    // The clock is where the refused ticks left it.
    same(
        "clock after refused ticks",
        client.poll(1.0),
        direct.poll(1.0),
    );

    // A forbidden disturb has no direct counterpart (the mock supports
    // it); what the wire must say is that *this server* refuses faults.
    let e = client
        .disturb(&id(LASER), "lock.state", MhsValue::Float(2.0))
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(m) if m.contains("not allowed")),
        "{e:?}"
    );
    assert_eq!(
        client.read(&id(LASER), "lock.state").unwrap().value,
        MhsValue::Float(0.0),
        "nothing reached the device"
    );

    stop(client, server);
}

#[test]
fn an_error_on_the_wire_carries_kind_message_and_detail() {
    let mut server = WireServer::new(MockMHS::new());
    let line = server
        .handle_line(r#"{"id":5,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":250.0}}"#)
        .unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["id"], 5);
    assert_eq!(response["ok"], false);
    assert!(response.get("result").is_none());

    // The shape a non-Rust implementer sees.
    assert_eq!(response["error"]["kind"], "safety_violation");
    assert_eq!(
        response["error"]["detail"]["SafetyViolation"][0],
        "mock-thermal-01:bath.setpoint"
    );
    assert!(response["error"]["detail"]["SafetyViolation"][1]
        .as_str()
        .unwrap()
        .contains("outside declared range (0.0, 100.0)"));

    // The shape a Rust client rebuilds.
    let error: WireError = serde_json::from_value(response["error"].clone()).unwrap();
    assert_eq!(error.kind, WireErrorKind::SafetyViolation);
    assert_eq!(
        error.detail,
        MhsError::SafetyViolation(
            "mock-thermal-01:bath.setpoint".into(),
            "value Float(250.0) outside declared range (0.0, 100.0)".into()
        )
    );
    assert_eq!(error.message, error.detail.to_string());
}

#[test]
fn every_mhs_error_maps_to_its_own_kind_and_back() {
    let cases: [(MhsError, WireErrorKind); 7] = [
        (MhsError::Unknown("x".into()), WireErrorKind::Unknown),
        (
            MhsError::SafetyViolation("d:c".into(), "why".into()),
            WireErrorKind::SafetyViolation,
        ),
        (
            MhsError::GrantRequired("d:c is destructive".into()),
            WireErrorKind::GrantRequired,
        ),
        (MhsError::Aborted("why".into()), WireErrorKind::Aborted),
        (MhsError::BadValue("bad".into()), WireErrorKind::BadValue),
        (MhsError::NotMonotonic, WireErrorKind::NotMonotonic),
        (
            MhsError::Transport("io: gone".into()),
            WireErrorKind::Transport,
        ),
    ];
    for (error, kind) in cases {
        let wire = WireError::from_error(&error);
        assert_eq!(wire.kind, kind, "{error:?}");
        assert_eq!(wire.detail, error);
        assert_eq!(wire.message, error.to_string());
        // …and the whole thing survives JSON.
        let json = serde_json::to_value(&wire).unwrap();
        assert_eq!(serde_json::from_value::<WireError>(json).unwrap(), wire);
    }
    // A payload-less variant is a bare string on the wire.
    assert_eq!(
        serde_json::to_value(MhsError::NotMonotonic).unwrap(),
        "NotMonotonic"
    );
}

#[test]
fn every_wire_error_kind_has_exactly_one_stable_spelling() {
    use WireErrorKind::*;
    let spellings = [
        (Unknown, "unknown"),
        (SafetyViolation, "safety_violation"),
        (GrantRequired, "grant_required"),
        (Aborted, "aborted"),
        (BadValue, "bad_value"),
        (NotMonotonic, "not_monotonic"),
        (Transport, "transport"),
        (BadRequest, "bad_request"),
        (MethodNotFound, "method_not_found"),
        (Forbidden, "forbidden"),
    ];
    for (kind, spelling) in spellings {
        assert_eq!(kind.as_str(), spelling);
        assert_eq!(kind.to_string(), spelling);
        assert_eq!(serde_json::to_value(kind).unwrap(), json!(spelling));
        assert_eq!(
            serde_json::from_value::<WireErrorKind>(json!(spelling)).unwrap(),
            kind
        );
    }
    // The schema a non-Rust implementer validates against enumerates
    // those spellings and nothing else, and `WireError` requires all
    // three members.
    let kinds = schemars::schema_for!(WireErrorKind);
    // schemars writes one single-value enum per variant (each carries its
    // own description); collect them in order.
    let listed: Vec<String> = kinds
        .schema
        .subschemas
        .unwrap()
        .one_of
        .unwrap()
        .iter()
        .map(|variant| {
            let variant: Value = serde_json::to_value(variant).unwrap();
            let values = variant["enum"].as_array().unwrap();
            assert_eq!(values.len(), 1, "{variant}");
            values[0].as_str().unwrap().to_string()
        })
        .collect();
    assert_eq!(listed, spellings.map(|(_, s)| s.to_string()));
    let error = schemars::schema_for!(WireError);
    let object = error.schema.object.unwrap();
    let required: Vec<&str> = object.required.iter().map(String::as_str).collect();
    assert_eq!(required, ["detail", "kind", "message"]);
}

// ──────────────────────────────────────────────────────────────────────
// 3. Server robustness
// ──────────────────────────────────────────────────────────────────────

/// What a server did with one line.
#[derive(Debug, PartialEq)]
enum Seen {
    /// Nothing came back: a blank line or a notification.
    Nothing,
    /// A successful response with this id.
    Ok(u64),
    /// A failed response with this id (`None` for `"id": null`), this
    /// kind and this message.
    Failed {
        id: Option<u64>,
        kind: String,
        message: String,
    },
}

fn observe(server: &mut WireServer<MockMHS>, line: &str) -> Seen {
    let Some(response) = server.handle_line(line) else {
        return Seen::Nothing;
    };
    let response: Value = serde_json::from_str(&response)
        .unwrap_or_else(|e| panic!("response is not JSON ({e}): {response}"));
    let id = match &response["id"] {
        Value::Null => None,
        v => Some(v.as_u64().unwrap_or_else(|| panic!("id is not a u64: {v}"))),
    };
    match response["ok"].as_bool() {
        Some(true) => {
            assert!(response.get("result").is_some(), "{response}");
            assert!(response.get("error").is_none(), "{response}");
            Seen::Ok(id.expect("a response has an id"))
        }
        Some(false) => {
            assert!(response.get("result").is_none(), "{response}");
            Seen::Failed {
                id,
                kind: response["error"]["kind"].as_str().unwrap().to_string(),
                message: response["error"]["message"].as_str().unwrap().to_string(),
            }
        }
        other => panic!("response has no boolean `ok` ({other:?}): {response}"),
    }
}

fn bad_request(id: Option<u64>) -> Seen {
    Seen::Failed {
        id,
        kind: "bad_request".into(),
        message: String::new(),
    }
}

fn failed(id: Option<u64>, kind: &str) -> Seen {
    Seen::Failed {
        id,
        kind: kind.into(),
        message: String::new(),
    }
}

#[test]
fn the_server_answers_garbage_with_bad_request_and_never_panics() {
    let mib = "x".repeat(1 << 20);
    let deep_arrays = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
    let deep_objects = format!("{}0{}", r#"{"a":"#.repeat(10_000), "}".repeat(10_000));
    let shallow = format!("{}0{}", r#"{"a":"#.repeat(100), "}".repeat(100));

    // (line, what comes back, substrings the message must carry)
    let cases: Vec<(String, Seen, Vec<&str>)> = vec![
        // Blank lines produce nothing.
        ("".into(), Seen::Nothing, vec![]),
        ("   ".into(), Seen::Nothing, vec![]),
        ("\t \r\n".into(), Seen::Nothing, vec![]),
        // Not JSON at all.
        ("not json".into(), bad_request(None), vec!["not JSON"]),
        ("{\"id\":1,\"method\":\"discover\",\"params\":{}} trailing".into(), bad_request(None), vec![]),
        // Two objects on one line: neither is acted on.
        (
            "{\"id\":1,\"method\":\"discover\",\"params\":{}} {\"id\":2,\"method\":\"discover\",\"params\":{}}".into(),
            bad_request(None),
            vec![],
        ),
        // JSON, but not an object.
        ("[1,2]".into(), bad_request(None), vec!["not an array"]),
        ("null".into(), bad_request(None), vec!["not null"]),
        ("5".into(), bad_request(None), vec!["not a number"]),
        ("true".into(), bad_request(None), vec!["not a boolean"]),
        ("\"text\"".into(), bad_request(None), vec!["not a string"]),
        // An object with no `id` is a notification, however broken: acted
        // on where it can be, and never answered (the desync F7 found was
        // this silence missing — see red_team_m4.rs r4). The framing
        // failures above, where no id could be read at all, still answer.
        ("{}".into(), Seen::Nothing, vec![]),
        (r#"{"method":5}"#.into(), Seen::Nothing, vec![]),
        (r#"{"id":1,"method":5}"#.into(), bad_request(Some(1)), vec!["`method` must be a string"]),
        (r#"{"id":1,"method":"discover","jsonrpc":"2.0"}"#.into(), bad_request(Some(1)), vec!["`jsonrpc`"]),
        // An id that cannot be echoed gets `null`; one that can is echoed.
        (r#"{"id":"not-a-number","method":"discover","params":{}}"#.into(), bad_request(None), vec!["`id`"]),
        (r#"{"id":-1,"method":"discover","params":{}}"#.into(), bad_request(None), vec!["`id`"]),
        (r#"{"id":1.5,"method":"discover","params":{}}"#.into(), bad_request(None), vec!["`id`"]),
        (r#"{"id":18446744073709551616,"method":"discover","params":{}}"#.into(), bad_request(None), vec!["`id`"]),
        // An unknown method.
        (r#"{"method":"nope","id":1}"#.into(), failed(Some(1), "method_not_found"), vec!["`nope`"]),
        // Params: missing, extra, wrong shape, wrong type.
        (r#"{"id":1,"method":"write","params":{"device":"x"}}"#.into(), bad_request(Some(1)), vec!["missing parameter `channel`"]),
        (r#"{"id":1,"method":"write","params":{"device":"x","channel":"y"}}"#.into(), bad_request(Some(1)), vec!["missing parameter `value`"]),
        (r#"{"id":1,"method":"write","params":{"device":5,"channel":"y","value":1}}"#.into(), bad_request(Some(1)), vec!["`device` must be a string"]),
        (r#"{"id":1,"method":"discover","params":{"x":1}}"#.into(), bad_request(Some(1)), vec!["unknown parameter `x`"]),
        (r#"{"id":1,"method":"discover","params":{"device":"x"}}"#.into(), bad_request(Some(1)), vec!["unknown parameter `device`"]),
        (r#"{"id":1,"method":"discover","params":[]}"#.into(), bad_request(Some(1)), vec!["`params` must be an object"]),
        (r#"{"id":1,"method":"poll","params":{}}"#.into(), bad_request(Some(1)), vec!["missing parameter `dt`"]),
        (r#"{"id":1,"method":"poll","params":{"dt":"5"}}"#.into(), bad_request(Some(1)), vec!["`dt` must be a number"]),
        (r#"{"id":1,"method":"poll","params":{"dt":null}}"#.into(), bad_request(Some(1)), vec!["`dt` must be a number"]),
        // A value is a scalar: never an array, an object, or the tagged form.
        (r#"{"id":1,"method":"write","params":{"device":"x","channel":"y","value":[1]}}"#.into(), bad_request(Some(1)), vec!["`value` is not a value"]),
        (r#"{"id":1,"method":"write","params":{"device":"x","channel":"y","value":{"Float":1}}}"#.into(), bad_request(Some(1)), vec!["`value` is not a value"]),
        // Steps are checked one by one before anything runs.
        (r#"{"id":1,"method":"run_program","params":{"steps":{}}}"#.into(), bad_request(Some(1)), vec!["`steps` must be an array"]),
        (r#"{"id":1,"method":"run_program","params":{"steps":[5]}}"#.into(), bad_request(Some(1)), vec!["`steps[0]`", "must be an object"]),
        (r#"{"id":1,"method":"run_program","params":{"steps":[{"device":"x","channel":"y","value":1,"extra":true}]}}"#.into(), bad_request(Some(1)), vec!["`steps[0]`", "`extra`"]),
        (r#"{"id":1,"method":"run_program","params":{"steps":[{"device":"x","channel":"y"}]}}"#.into(), bad_request(Some(1)), vec!["`steps[0]`", "missing parameter `value`"]),
        (r#"{"id":1,"method":"run_program","params":{"steps":[{},{}]}}"#.into(), bad_request(Some(1)), vec!["`steps[0]`", "missing parameter `device`"]),
        // The device's own refusals are not `bad_request`.
        (r#"{"id":1,"method":"abort","params":{"device":"mock-thermal-01","reason":"   "}}"#.into(), failed(Some(1), "bad_value"), vec![]),
        // Notifications: acted on, never answered — well-formed or not.
        (r#"{"id":null,"method":"discover","params":{}}"#.into(), Seen::Nothing, vec![]),
        (r#"{"method":"discover"}"#.into(), Seen::Nothing, vec![]),
        (r#"{"method":"nope"}"#.into(), Seen::Nothing, vec![]),
        (r#"{"method":"write","params":{"device":"x"}}"#.into(), Seen::Nothing, vec![]),
        (r#"{"id":null,"method":"discover","params":{"x":1}}"#.into(), Seen::Nothing, vec![]),
        // Params may be omitted for a method that takes none.
        (r#"{"id":1,"method":"discover"}"#.into(), Seen::Ok(1), vec![]),
        // Non-finite dt spellings: the three, in any case; nothing else.
        (r#"{"id":1,"method":"poll","params":{"dt":"NaN"}}"#.into(), failed(Some(1), "not_monotonic"), vec![]),
        (r#"{"id":1,"method":"poll","params":{"dt":"-INF"}}"#.into(), failed(Some(1), "not_monotonic"), vec![]),
        (r#"{"id":1,"method":"poll","params":{"dt":"infinity"}}"#.into(), bad_request(Some(1)), vec!["`dt` must be a number"]),
        // A 1 MiB line: as garbage, as an unknown parameter, as a value
        // the device refuses for its own reasons.
        (mib.clone(), bad_request(None), vec!["not JSON"]),
        (
            format!(r#"{{"id":7,"method":"discover","params":{{"pad":"{mib}"}}}}"#),
            bad_request(Some(7)),
            vec!["unknown parameter `pad`"],
        ),
        (
            format!(r#"{{"id":7,"method":"write","params":{{"device":"mock-thermal-01","channel":"bath.setpoint","value":"{mib}"}}}}"#),
            failed(Some(7), "bad_value"),
            vec![],
        ),
        // U+FFFD replacement characters, wherever they land.
        ("\u{FFFD}".into(), bad_request(None), vec!["not JSON"]),
        (
            format!("\u{FFFD}{mib}"),
            bad_request(None),
            vec!["not JSON"],
        ),
        // …and inside a JSON string, where it is a perfectly good
        // character: the device simply does not exist.
        (
            format!(r#"{{"id":1,"method":"write","params":{{"device":"{}","channel":"y","value":1}}}}"#, "\u{FFFD}"),
            failed(Some(1), "unknown"),
            vec!["\u{FFFD}"],
        ),
        (
            format!(r#"{{"id":1,"method":"discover","params":{{"x":"{mib}{}"}}}}"#, '\u{FFFD}'),
            bad_request(Some(1)),
            vec!["unknown parameter `x`"],
        ),
        // Deep nesting: past serde_json's recursion limit is a
        // `bad_request`, not a crash; under it, the line is simply wrong.
        (deep_arrays, bad_request(None), vec![]),
        (deep_objects, bad_request(None), vec![]),
        (
            format!(r#"{{"id":1,"method":"discover","params":{{"deep":{shallow}}}}}"#),
            bad_request(Some(1)),
            vec!["unknown parameter `deep`"],
        ),
        // A raw control character inside a JSON string is not JSON.
        ("{\"id\":1,\"method\":\"discover\",\"params\":{\"a\":\"\u{1}\"}}".into(), bad_request(None), vec!["not JSON"]),
        // And, for contrast, a request that is simply right.
        (r#"{"id":1,"method":"read","params":{"device":"mock-thermal-01","channel":"bath.temperature"}}"#.into(), Seen::Ok(1), vec![]),
        (r#"{"id":18446744073709551615,"method":"discover","params":{}}"#.into(), Seen::Ok(u64::MAX), vec![]),
    ];

    let mut server = WireServer::new(MockMHS::new());
    for (line, expected, substrings) in &cases {
        let seen = observe(&mut server, line);
        let matches = match (&seen, expected) {
            (Seen::Nothing, Seen::Nothing) => true,
            (Seen::Ok(a), Seen::Ok(b)) => a == b,
            (
                Seen::Failed {
                    id: a, kind: ka, ..
                },
                Seen::Failed {
                    id: b, kind: kb, ..
                },
            ) => a == b && ka == kb,
            _ => false,
        };
        assert!(
            matches,
            "line {line:.120}:\n  saw      {seen:?}\n  expected {expected:?}"
        );
        if let Seen::Failed { message, .. } = &seen {
            for needle in substrings {
                assert!(
                    message.contains(needle),
                    "line {line:.120}: message {message} does not mention {needle:?}"
                );
            }
        }
        // The device never moved on a malformed request.
        assert_eq!(
            server
                .client_mut()
                .read(&id(THERMAL), "bath.setpoint")
                .unwrap()
                .value,
            MhsValue::Float(22.0),
            "line {line:.120} changed the device"
        );
    }
}

#[test]
fn a_notification_is_acted_on_and_never_answered() {
    let mut server = WireServer::new(MockMHS::new());
    let thermal = id(THERMAL);
    let laser = id(LASER);

    // A well-formed notification writes, and says nothing.
    assert_eq!(
        server.handle_line(r#"{"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":30.0}}"#),
        None
    );
    assert_eq!(
        server
            .client_mut()
            .read(&thermal, "bath.setpoint")
            .unwrap()
            .value,
        MhsValue::Float(30.0),
        "the notification was acted on"
    );
    // An explicit `id: null` is a notification too.
    assert_eq!(server.handle_line(r#"{"id":null,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":31.0}}"#), None);
    assert_eq!(
        server
            .client_mut()
            .read(&thermal, "bath.setpoint")
            .unwrap()
            .value,
        MhsValue::Float(31.0)
    );

    // A malformed notification is equally silent, and does nothing.
    assert_eq!(
        server.handle_line(r#"{"method":"write","params":{"device":"mock-thermal-01"}}"#),
        None
    );
    assert_eq!(server.handle_line(r#"{"method":"disturb","params":{"device":"mock-laser-01","channel":"lock.state","value":2.0}}"#), None);
    assert_eq!(
        server
            .client_mut()
            .read(&laser, "lock.state")
            .unwrap()
            .value,
        MhsValue::Float(0.0),
        "a forbidden disturb reached the device through a notification"
    );
    assert_eq!(
        server
            .client_mut()
            .read(&thermal, "bath.setpoint")
            .unwrap()
            .value,
        MhsValue::Float(31.0)
    );

    // `id: 0` is a request, not a notification.
    let answered = server
        .handle_line(r#"{"id":0,"method":"discover","params":{}}"#)
        .unwrap();
    assert!(
        answered.starts_with(r#"{"id":0,"ok":true,"result":["#),
        "{answered}"
    );
}

#[test]
fn client_mut_is_the_server_s_own_client() {
    let mut server = WireServer::new(MockMHS::new());
    // An operator writes straight into the client behind the server…
    server
        .client_mut()
        .write(&id(THERMAL), "bath.setpoint", MhsValue::Float(30.0))
        .unwrap();
    // …and the wire reads exactly that.
    let line = server
        .handle_line(r#"{"id":1,"method":"read","params":{"device":"mock-thermal-01","channel":"bath.setpoint"}}"#)
        .unwrap();
    assert!(line.contains(r#""value":30.0"#), "{line}");
}

// ──────────────────────────────────────────────────────────────────────
// 4. A client on a dead connection
// ──────────────────────────────────────────────────────────────────────

#[test]
fn a_client_whose_reader_is_at_end_of_input_sees_the_connection_close() {
    let closed = || MhsError::Transport("wire: connection closed".into());
    let thermal = id(THERMAL);

    let mut client = WireClient::new(Cursor::new(Vec::<u8>::new()), Vec::new());
    assert_eq!(client.call("discover", json!({})).unwrap_err(), closed());
    assert_eq!(client.discover().unwrap_err(), closed());
    assert_eq!(
        client.read(&thermal, "bath.setpoint").unwrap_err(),
        closed()
    );
    assert_eq!(
        client
            .write(&thermal, "bath.setpoint", MhsValue::Float(30.0))
            .unwrap_err(),
        closed()
    );
    assert_eq!(client.run_program(vec![]).unwrap_err(), closed());
    assert_eq!(client.abort(&thermal, "test").unwrap_err(), closed());
    assert_eq!(
        client.hold_grant(&thermal, "bath.setpoint").unwrap_err(),
        closed()
    );
    assert_eq!(
        client.release_grant(&thermal, "bath.setpoint").unwrap_err(),
        closed()
    );
    assert_eq!(client.poll(1.0).unwrap_err(), closed());
    assert_eq!(
        client
            .disturb(&thermal, "bath.setpoint", MhsValue::Float(1.0))
            .unwrap_err(),
        closed()
    );
    // Still closed, and no id was reused: the calls above were requests
    // 1 to 10; this is 11.
    assert_eq!(client.call("discover", json!({})).unwrap_err(), closed());

    // A reader that fails rather than ends is an io error, as a Transport.
    let mut client = WireClient::new(BrokenReader, Vec::new());
    assert_eq!(
        client.call("discover", json!({})).unwrap_err(),
        MhsError::Transport("io: read end broken".into())
    );
}

#[test]
fn a_client_whose_writer_is_closed_reports_a_transport_error() {
    let mut client = WireClient::new(Cursor::new(Vec::<u8>::new()), ClosedWriter);
    let e = client.discover().unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(m) if m.starts_with("io: ")),
        "{e:?}"
    );
    // Nothing was read from the response side, so a later call sees the
    // same closed writer rather than a stale answer.
    assert!(client.discover().is_err());
}

// ──────────────────────────────────────────────────────────────────────
// 5. Int versus Float
// ──────────────────────────────────────────────────────────────────────

#[test]
fn an_int_stays_an_int_and_a_float_stays_a_float() {
    let (mut client, server) = spawn_server(false);
    let thermal = id(THERMAL);
    let setpoint = "bath.setpoint";

    let wrote = client.write(&thermal, setpoint, MhsValue::Int(65)).unwrap();
    assert_eq!(wrote.value, MhsValue::Int(65));
    assert_eq!(
        client.read(&thermal, setpoint).unwrap().value,
        MhsValue::Int(65)
    );

    let wrote = client
        .write(&thermal, setpoint, MhsValue::Float(65.5))
        .unwrap();
    assert_eq!(wrote.value, MhsValue::Float(65.5));
    assert_eq!(
        client.read(&thermal, setpoint).unwrap().value,
        MhsValue::Float(65.5)
    );

    // `65.0` is a Float, not an Int that happens to be whole: the
    // spelling is the type, and the wire keeps it.
    let wrote = client
        .write(&thermal, setpoint, MhsValue::Float(65.0))
        .unwrap();
    assert_eq!(wrote.value, MhsValue::Float(65.0));
    assert_eq!(
        client.read(&thermal, setpoint).unwrap().value,
        MhsValue::Float(65.0)
    );

    // Booleans and strings cross the same way.
    let receipt = client
        .run_program(vec![Command {
            device: id(MICROSCOPE),
            channel: "camera.gain".into(),
            value: MhsValue::Int(7),
        }])
        .unwrap();
    assert!(receipt.completed);
    assert_eq!(
        client.read(&id(MICROSCOPE), "camera.gain").unwrap().value,
        MhsValue::Int(7)
    );

    stop(client, server);
}

#[test]
fn the_wire_spells_an_int_and_a_float_differently() {
    let mut server = WireServer::new(MockMHS::new());
    let write = |server: &mut WireServer<MockMHS>, id: u64, value: &str| {
        server
            .handle_line(&format!(
                r#"{{"id":{id},"method":"write","params":{{"device":"mock-thermal-01","channel":"bath.setpoint","value":{value}}}}}"#
            ))
            .unwrap()
    };
    assert!(
        write(&mut server, 1, "65").contains(r#""value":65,"t":"#),
        "an Int goes out as 65"
    );
    assert!(
        write(&mut server, 2, "65.0").contains(r#""value":65.0,"t":"#),
        "a Float goes out as 65.0, not 65"
    );
    assert!(write(&mut server, 3, "65.5").contains(r#""value":65.5,"t":"#));
    // The tagged form is not a value.
    let seen = server.handle_line(
        r#"{"id":4,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":{"Int":65}}}"#,
    ).unwrap();
    assert!(seen.contains(r#""kind":"bad_request""#), "{seen}");
}

#[test]
fn the_client_refuses_a_non_finite_float_before_touching_the_wire() {
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut client = WireClient::new(Cursor::new(Vec::<u8>::new()), Recording(Rc::clone(&sent)));
    let thermal = id(THERMAL);
    let laser = id(LASER);

    for f in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let e = client
            .write(&thermal, "bath.setpoint", MhsValue::Float(f))
            .unwrap_err();
        assert!(
            matches!(&e, MhsError::BadValue(m) if m.starts_with("mock-thermal-01:bath.setpoint: ") && m.contains("no JSON form")),
            "{e:?}"
        );
        let e = client
            .disturb(&laser, "lock.state", MhsValue::Float(f))
            .unwrap_err();
        assert!(matches!(&e, MhsError::BadValue(_)), "{e:?}");
        // An Int is always finite.
        assert!(client
            .write(&thermal, "bath.setpoint", MhsValue::Int(1))
            .is_err());
    }

    // A program with one unsendable step is refused as a whole, before
    // any step is sent: a direct call would run the steps before it.
    let program = vec![
        cmd(THERMAL, "bath.setpoint", 30.0),
        cmd(THERMAL, "pump.duty", f64::NAN),
    ];
    let e = client.run_program(program).unwrap_err();
    assert!(
        matches!(&e, MhsError::BadValue(m) if m.starts_with("step 1 (mock-thermal-01:pump.duty): ")),
        "{e:?}"
    );

    // Exactly the three finite requests above were written — the Int
    // writes went out (and failed only because nobody answers) — and
    // nothing else was.
    let sent = String::from_utf8(sent.borrow().clone()).unwrap();
    let lines: Vec<Value> = sent
        .lines()
        .map(|line| serde_json::from_str(line).expect("a request line"))
        .collect();
    assert_eq!(lines.len(), 3, "{sent}");
    for line in &lines {
        assert_eq!(line["method"], "write");
        assert_eq!(line["params"]["value"], 1, "{line}");
    }
}

/// The wire form of a `Sample` and of a `Command` carries exactly the
/// members the crate's own JSON for those types has — no more, no fewer.
/// The wire encodes `value` differently (a scalar, not a tagged object),
/// which takes a hand-written mirror of each type inside `mhs::wire`;
/// this is what keeps a mirror from quietly dropping a field the day one
/// is added to the type it mirrors.
#[test]
fn the_wire_carries_every_member_of_a_sample_and_a_command() {
    let sample = Sample {
        device: "d".into(),
        channel: "c".into(),
        value: MhsValue::Float(1.5),
        t: 2.0,
    };
    let ours: Value = serde_json::to_value(&sample).unwrap();
    let mut server = WireServer::new(MockMHS::new());
    server
        .client_mut()
        .write(&id(THERMAL), "bath.setpoint", MhsValue::Float(1.5))
        .unwrap();
    let line = server
        .handle_line(r#"{"id":1,"method":"read","params":{"device":"mock-thermal-01","channel":"bath.setpoint"}}"#)
        .unwrap();
    let theirs: Value = serde_json::from_str::<Value>(&line).unwrap()["result"].clone();
    assert_eq!(
        ours.as_object().unwrap().keys().collect::<Vec<_>>(),
        theirs.as_object().unwrap().keys().collect::<Vec<_>>()
    );
    assert_eq!(
        ours["value"],
        json!({"Float": 1.5}),
        "the crate's JSON tags the value"
    );
    assert_eq!(theirs["value"], json!(1.5), "the wire does not");

    let command = cmd(THERMAL, "bath.setpoint", 30.0);
    let ours: Value = serde_json::to_value(&command).unwrap();
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut client = WireClient::new(Cursor::new(Vec::<u8>::new()), Recording(Rc::clone(&sent)));
    let _ = client.run_program(vec![command]);
    let sent: Value = serde_json::from_slice(&sent.borrow()).unwrap();
    let theirs = &sent["params"]["steps"][0];
    assert_eq!(
        ours.as_object().unwrap().keys().collect::<Vec<_>>(),
        theirs.as_object().unwrap().keys().collect::<Vec<_>>()
    );
    assert_eq!(ours["value"], json!({"Float": 30.0}));
    assert_eq!(theirs["value"], json!(30.0));
}

// ──────────────────────────────────────────────────────────────────────
// 6. Fault injection
// ──────────────────────────────────────────────────────────────────────

#[test]
fn disturb_works_only_on_a_server_that_allows_faults() {
    let disturb = r#"{"id":12,"method":"disturb","params":{"device":"mock-laser-01","channel":"lock.state","value":2.0}}"#;
    let read =
        r#"{"id":13,"method":"read","params":{"device":"mock-laser-01","channel":"lock.state"}}"#;

    // With faults allowed: a readable-only channel no command could ever
    // reach takes a value from the world, and the sample says so.
    let mut server = WireServer::with_faults(MockMHS::new());
    server
        .handle_line(r#"{"id":1,"method":"poll","params":{"dt":0.5}}"#)
        .unwrap();
    let line = server.handle_line(disturb).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["ok"], true);
    assert_eq!(
        response["result"],
        json!({"device": "mock-laser-01", "channel": "lock.state", "value": 2.0, "t": 0.5})
    );
    let line = server.handle_line(read).unwrap();
    assert!(line.contains(r#""value":2.0"#), "{line}");
    // The lock breaks; the sample reads back Float(0.0).
    let line = server
        .handle_line(r#"{"id":14,"method":"disturb","params":{"device":"mock-laser-01","channel":"lock.state","value":0.0}}"#)
        .unwrap();
    assert!(line.contains(r#""value":0.0,"t":0.5"#), "{line}");
    let line = server.handle_line(read).unwrap();
    assert!(line.contains(r#""value":0.0"#), "{line}");
    // An agent still cannot command the lock: only physics can.
    let line = server
        .handle_line(r#"{"id":15,"method":"write","params":{"device":"mock-laser-01","channel":"lock.state","value":2.0}}"#)
        .unwrap();
    assert!(line.contains(r#""kind":"unknown""#), "{line}");

    // With faults forbidden: the same call is `forbidden`, its detail is
    // a Transport saying why, and the device is untouched.
    let mut server = WireServer::new(MockMHS::new());
    let line = server.handle_line(disturb).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        response,
        json!({
            "id": 12,
            "ok": false,
            "error": {
                "kind": "forbidden",
                "message": quilt_mhs::mhs::wire::DISTURB_FORBIDDEN,
                "detail": {"Transport": quilt_mhs::mhs::wire::DISTURB_FORBIDDEN},
            }
        })
    );
    let line = server.handle_line(read).unwrap();
    assert!(line.contains(r#""value":0.0,"t":0.0"#), "{line}");

    // And over a real connection, each way.
    let (mut client, server) = spawn_server(true);
    let laser = id(LASER);
    let s = client
        .disturb(&laser, "lock.state", MhsValue::Float(2.0))
        .unwrap();
    assert_eq!(s.value, MhsValue::Float(2.0));
    assert_eq!(
        client.read(&laser, "lock.state").unwrap().value,
        MhsValue::Float(2.0)
    );
    let s = client
        .disturb(&laser, "lock.state", MhsValue::Float(0.0))
        .unwrap();
    assert_eq!(s.value, MhsValue::Float(0.0));
    // What disturb does not bypass: the channel must exist, and the
    // value must be a value for that channel.
    assert!(matches!(
        client.disturb(&laser, "nope", MhsValue::Float(1.0)),
        Err(MhsError::Unknown(_))
    ));
    assert!(matches!(
        client.disturb(&laser, "lock.state", MhsValue::Str("locked".into())),
        Err(MhsError::BadValue(_))
    ));
    stop(client, server);

    let (mut client, server) = spawn_server(false);
    let e = client
        .disturb(&laser, "lock.state", MhsValue::Float(2.0))
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(m) if m.contains("not allowed")),
        "{e:?}"
    );
    stop(client, server);
}

// ──────────────────────────────────────────────────────────────────────
// 7. Framing
// ──────────────────────────────────────────────────────────────────────

#[test]
fn two_hundred_requests_over_one_connection_keep_their_ids() {
    // A scripted server that answers each request with its own id as the
    // result, so a client that drifted would read the wrong id.
    let mut script = Vec::new();
    for i in 1..=200u64 {
        script.extend_from_slice(format!(r#"{{"id":{i},"ok":true,"result":{i}}}"#).as_bytes());
        script.push(b'\n');
    }
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut client = WireClient::new(Cursor::new(script), Recording(Rc::clone(&sent)));
    for i in 1..=200u64 {
        assert_eq!(client.call("discover", json!({})).unwrap(), Value::from(i));
    }
    // And what it wrote was 200 well-formed requests, numbered 1..=200.
    let sent = String::from_utf8(sent.borrow().clone()).unwrap();
    let lines: Vec<Value> = sent
        .lines()
        .map(|line| serde_json::from_str(line).expect("a request line"))
        .collect();
    assert_eq!(lines.len(), 200);
    for (i, request) in lines.iter().enumerate() {
        let id = u64::try_from(i).unwrap() + 1;
        assert_eq!(
            request,
            &json!({"id": id, "method": "discover", "params": {}})
        );
    }

    // The same against a real server: every answer belongs to its request.
    let (mut client, server) = spawn_server(false);
    let thermal = id(THERMAL);
    for i in 1..=200u64 {
        assert_eq!(client.poll(1.0).unwrap(), i as f64);
        let sample = client.read(&thermal, "bath.setpoint").unwrap();
        assert_eq!(sample.t, i as f64);
    }
    stop(client, server);
}

// ──────────────────────────────────────────────────────────────────────
// The client against a lying server
// ──────────────────────────────────────────────────────────────────────

/// One round trip against a server that says exactly `script`.
fn exchange(script: &[u8]) -> MhsResult<Value> {
    let mut client = WireClient::new(Cursor::new(script.to_vec()), Vec::new());
    client.call("discover", json!({}))
}

#[test]
fn a_client_rejects_responses_that_do_not_answer_its_request() {
    let transport = |m: &str| MhsError::Transport(m.to_string());
    assert_eq!(
        exchange(b"").unwrap_err(),
        transport("wire: connection closed")
    );
    assert_eq!(
        exchange(b"{\"id\":2,\"ok\":true,\"result\":7}\n").unwrap_err(),
        transport("wire: response id mismatch")
    );
    assert_eq!(
        exchange(b"{\"id\":\"1\",\"ok\":true,\"result\":7}\n").unwrap_err(),
        transport("wire: response id mismatch")
    );
    assert_eq!(
        exchange(b"{\"ok\":true,\"result\":7}\n").unwrap_err(),
        transport("wire: response id mismatch")
    );
    assert_eq!(
        exchange(b"{\"id\":1,\"ok\":true}\n").unwrap_err(),
        transport("wire: response has no `result` member")
    );
    assert_eq!(
        exchange(b"{\"id\":1,\"result\":7}\n").unwrap_err(),
        transport("wire: response has no boolean `ok` member")
    );
    assert_eq!(
        exchange(b"{\"id\":1,\"ok\":\"yes\",\"result\":7}\n").unwrap_err(),
        transport("wire: response has no boolean `ok` member")
    );
    assert_eq!(
        exchange(b"[1]\n").unwrap_err(),
        transport("wire: response is not a JSON object")
    );
    assert!(
        matches!(exchange(b"garbage\n").unwrap_err(), MhsError::Transport(m) if m.starts_with("wire: response is not JSON: ")),
        "a non-JSON response"
    );
    assert!(
        matches!(exchange(b"   \n").unwrap_err(), MhsError::Transport(m) if m.starts_with("wire: response is not JSON: ")),
        "a blank response"
    );
    assert_eq!(
        exchange(b"\xff\xfe\n").unwrap_err(),
        transport("wire: response is not UTF-8")
    );
    // A last line without its newline is still a line.
    assert_eq!(
        exchange(b"{\"id\":1,\"ok\":true,\"result\":7}").unwrap(),
        json!(7)
    );

    // Errors: rebuilt from `detail`; `Transport(message)` without it.
    assert_eq!(
        exchange(b"{\"id\":1,\"ok\":false}\n").unwrap_err(),
        transport("wire: server returned an error without a message")
    );
    assert_eq!(
        exchange(b"{\"id\":1,\"ok\":false,\"error\":{\"message\":\"boom\"}}\n").unwrap_err(),
        transport("boom")
    );
    assert_eq!(
        exchange(b"{\"id\":1,\"ok\":false,\"error\":{\"message\":\"boom\",\"detail\":\"NotMonotonic\"}}\n").unwrap_err(),
        MhsError::NotMonotonic
    );
    assert_eq!(
        exchange(
            b"{\"id\":1,\"ok\":false,\"error\":{\"message\":\"boom\",\"detail\":{\"Aborted\":\"why\"}}}\n"
        )
        .unwrap_err(),
        MhsError::Aborted("why".into())
    );
    for detail in [r#"{"Nope":1}"#, "null", "7", r#"[1]"#] {
        let script =
            format!(r#"{{"id":1,"ok":false,"error":{{"message":"boom","detail":{detail}}}}}"#);
        assert_eq!(
            exchange(script.as_bytes()).unwrap_err(),
            transport("boom"),
            "detail {detail}"
        );
    }
    // An unknown `kind` is nothing to stumble on: the detail still wins.
    assert_eq!(
        exchange(
            b"{\"id\":1,\"ok\":false,\"error\":{\"kind\":\"something_new\",\"message\":\"boom\",\"detail\":\"NotMonotonic\"}}\n"
        )
        .unwrap_err(),
        MhsError::NotMonotonic
    );
}

#[test]
fn a_client_rejects_results_that_do_not_decode() {
    fn says(e: &MhsError, prefix: &str) -> bool {
        matches!(e, MhsError::Transport(m) if m.starts_with(prefix))
    }
    let mut client = WireClient::new(
        Cursor::new(b"{\"id\":1,\"ok\":true,\"result\":\"not a list\"}\n".to_vec()),
        Vec::new(),
    );
    assert!(says(
        &client.discover().unwrap_err(),
        "wire: result is not a list of device ids"
    ));

    let mut client = WireClient::new(
        Cursor::new(b"{\"id\":1,\"ok\":true,\"result\":{\"device\":\"d\",\"channel\":\"c\",\"value\":{\"Float\":1.0},\"t\":0.0}}\n".to_vec()),
        Vec::new(),
    );
    let e = client.read(&id("d"), "c").unwrap_err();
    assert!(says(&e, "wire: result is not a sample"), "{e:?}");
    assert!(e.to_string().contains("objects are not MHS values"), "{e}");

    let mut client = WireClient::new(
        Cursor::new(b"{\"id\":1,\"ok\":true,\"result\":\"0.5\"}\n".to_vec()),
        Vec::new(),
    );
    assert!(says(
        &client.poll(0.5).unwrap_err(),
        "wire: poll result is not a number"
    ));

    let mut client = WireClient::new(
        Cursor::new(b"{\"id\":1,\"ok\":true,\"result\":{}}\n".to_vec()),
        Vec::new(),
    );
    assert!(says(
        &client.hold_grant(&id("d"), "c").unwrap_err(),
        "wire: hold_grant answered with an object"
    ));
}

// ──────────────────────────────────────────────────────────────────────
// `serve`: the loop itself
// ──────────────────────────────────────────────────────────────────────

fn responses(output: &[u8]) -> Vec<Value> {
    std::str::from_utf8(output)
        .expect("responses are UTF-8")
        .lines()
        .map(|line| serde_json::from_str(line).expect("a response line"))
        .collect()
}

#[test]
fn serve_tolerates_crlf_blank_lines_bad_bytes_and_a_last_line_without_newline() {
    let mut input = Vec::new();
    input.extend_from_slice(b"{\"id\":1,\"method\":\"discover\",\"params\":{}}\r\n");
    input.extend_from_slice(b"   \n");
    input.extend_from_slice(b"{\"id\":null,\"method\":\"discover\",\"params\":{}}\n");
    input.extend_from_slice(b"\xff\xfe\n");
    input.extend_from_slice(b"{\"id\":2,\"method\":\"discover\"}"); // no newline, then EOF
    let mut output = Vec::new();
    serve(&mut MockMHS::new(), Cursor::new(input), &mut output, false).unwrap();
    let lines = responses(&output);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[0]["ok"], true);
    assert_eq!(lines[1]["id"], Value::Null);
    assert_eq!(lines[1]["error"]["kind"], "bad_request");
    assert!(lines[1]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("UTF-8"));
    assert_eq!(lines[2]["id"], 2);
    assert_eq!(lines[2]["ok"], true);
}

#[test]
fn serve_refuses_a_line_longer_than_the_limit_and_keeps_serving() {
    let mut input = Vec::new();
    input.extend_from_slice(
        format!(
            r#"{{"id":1,"method":"discover","params":{{"pad":"{}"}}}}"#,
            // Well past the limit, so the discarded tail itself spans
            // many discard chunks.
            "x".repeat(MAX_LINE_BYTES + 100_000)
        )
        .as_bytes(),
    );
    input.extend_from_slice(b"\n{\"id\":2,\"method\":\"discover\",\"params\":{}}\n");
    let mut output = Vec::new();
    serve(&mut MockMHS::new(), Cursor::new(input), &mut output, false).unwrap();
    let lines = responses(&output);
    assert_eq!(lines.len(), 2, "{lines:?}");
    // The line was never parsed, so there is no id to echo.
    assert_eq!(lines[0]["id"], Value::Null);
    assert_eq!(lines[0]["error"]["kind"], "bad_request");
    assert!(lines[0]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("longer than"));
    assert_eq!(lines[1]["id"], 2);
    assert_eq!(lines[1]["ok"], true);

    // A line exactly at the limit is served.
    let template = r#"{"id":3,"method":"discover","params":{"pad":"{}"}}"#;
    let fixed = template.replace("{}", "").len();
    let at_limit = template.replacen("{}", &"x".repeat(MAX_LINE_BYTES - fixed), 1);
    assert_eq!(
        at_limit.len(),
        MAX_LINE_BYTES,
        "fixture is exactly at the limit"
    );
    let mut output = Vec::new();
    serve(
        &mut MockMHS::new(),
        Cursor::new(at_limit.into_bytes()),
        &mut output,
        false,
    )
    .unwrap();
    let lines = responses(&output);
    assert_eq!(lines[0]["id"], 3);
    assert_eq!(lines[0]["error"]["kind"], "bad_request");
    assert!(lines[0]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("unknown parameter `pad`"));
}

#[test]
fn serve_works_for_a_dyn_client_and_for_a_wire_server() {
    // The free function takes a client it does not own, unsized included.
    let mut boxed: Box<dyn MhsClient> = Box::new(MockMHS::new());
    let mut output = Vec::new();
    serve(
        boxed.as_mut(),
        Cursor::new(b"{\"id\":1,\"method\":\"discover\",\"params\":{}}\n".to_vec()),
        &mut output,
        false,
    )
    .unwrap();
    assert_eq!(responses(&output)[0]["id"], 1);

    // The method on the server.
    let mut server = WireServer::with_faults(MockMHS::new());
    let mut output = Vec::new();
    server
        .serve(
            Cursor::new(b"{\"id\":1,\"method\":\"disturb\",\"params\":{\"device\":\"mock-laser-01\",\"channel\":\"lock.state\",\"value\":2.0}}\n".to_vec()),
            &mut output,
        )
        .unwrap();
    let lines = responses(&output);
    assert_eq!(lines[0]["ok"], true);
    assert_eq!(lines[0]["result"]["value"], 2.0);
}

// ──────────────────────────────────────────────────────────────────────
// The module docs are the protocol: their examples must be true
// ──────────────────────────────────────────────────────────────────────

#[test]
fn the_documented_examples_are_what_the_server_answers() {
    let fresh = || WireServer::new(MockMHS::new());

    let mut s = fresh();
    assert_eq!(
        s.handle_line(r#"{"id":1,"method":"discover","params":{}}"#)
            .unwrap(),
        r#"{"id":1,"ok":true,"result":["mock-arm-01","mock-incubator-01","mock-laser-01","mock-microscope-01","mock-plate-handler-01","mock-thermal-01"]}"#
    );

    let mut s = fresh();
    let line = s
        .handle_line(r#"{"id":2,"method":"manifest","params":{"device":"mock-thermal-01"}}"#)
        .unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert!(
        line.starts_with(
            r#"{"id":2,"ok":true,"result":{"device_id":"mock-thermal-01","model":"MockBath T1","#
        ),
        "{line}"
    );
    let manifest: DeviceManifest = serde_json::from_value(response["result"].clone()).unwrap();
    assert_eq!(manifest, s.client_mut().manifest(&id(THERMAL)).unwrap());

    let mut s = fresh();
    assert_eq!(
        s.handle_line(r#"{"id":3,"method":"read","params":{"device":"mock-thermal-01","channel":"bath.temperature"}}"#).unwrap(),
        r#"{"id":3,"ok":true,"result":{"device":"mock-thermal-01","channel":"bath.temperature","value":22.0,"t":0.0}}"#
    );

    let mut s = fresh();
    assert_eq!(
        s.handle_line(r#"{"id":4,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":37.5}}"#).unwrap(),
        r#"{"id":4,"ok":true,"result":{"device":"mock-thermal-01","channel":"bath.setpoint","value":37.5,"t":0.0}}"#
    );
    assert_eq!(
        s.handle_line(r#"{"id":5,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":250.0}}"#).unwrap(),
        r#"{"id":5,"ok":false,"error":{"kind":"safety_violation","message":"safety violation on mock-thermal-01:bath.setpoint: value Float(250.0) outside declared range (0.0, 100.0)","detail":{"SafetyViolation":["mock-thermal-01:bath.setpoint","value Float(250.0) outside declared range (0.0, 100.0)"]}}}"#
    );

    let mut s = fresh();
    assert_eq!(
        s.handle_line(r#"{"id":6,"method":"run_program","params":{"steps":[{"device":"mock-thermal-01","channel":"pump.duty","value":50},{"device":"mock-thermal-01","channel":"bath.setpoint","value":200.0}]}}"#).unwrap(),
        r#"{"id":6,"ok":true,"result":{"accepted_steps":1,"completed":false,"abort_reason":"safety violation on mock-thermal-01:bath.setpoint: value Float(200.0) outside declared range (0.0, 100.0)"}}"#
    );

    let mut s = fresh();
    assert_eq!(
        s.handle_line(r#"{"id":7,"method":"abort","params":{"device":"mock-thermal-01","reason":"operator: door open"}}"#).unwrap(),
        r#"{"id":7,"ok":true,"result":{"device":"mock-thermal-01","reason":"operator: door open","latched":true}}"#
    );

    let mut s = fresh();
    assert_eq!(
        s.handle_line(r#"{"id":8,"method":"hold_grant","params":{"device":"mock-arm-01","channel":"gripper.cmd"}}"#).unwrap(),
        r#"{"id":8,"ok":true,"result":null}"#
    );
    assert_eq!(
        s.handle_line(r#"{"id":9,"method":"release_grant","params":{"device":"mock-arm-01","channel":"gripper.cmd"}}"#).unwrap(),
        r#"{"id":9,"ok":true,"result":null}"#
    );

    let mut s = fresh();
    assert_eq!(
        s.handle_line(r#"{"id":10,"method":"poll","params":{"dt":0.5}}"#)
            .unwrap(),
        r#"{"id":10,"ok":true,"result":0.5}"#
    );
    assert_eq!(
        s.handle_line(r#"{"id":11,"method":"poll","params":{"dt":"nan"}}"#)
            .unwrap(),
        r#"{"id":11,"ok":false,"error":{"kind":"not_monotonic","message":"clock only advances","detail":"NotMonotonic"}}"#
    );

    let mut s = WireServer::with_faults(MockMHS::new());
    s.handle_line(r#"{"id":1,"method":"poll","params":{"dt":0.5}}"#)
        .unwrap();
    assert_eq!(
        s.handle_line(r#"{"id":12,"method":"disturb","params":{"device":"mock-laser-01","channel":"lock.state","value":2}}"#).unwrap(),
        r#"{"id":12,"ok":true,"result":{"device":"mock-laser-01","channel":"lock.state","value":2,"t":0.5}}"#
    );
    let mut s = fresh();
    assert_eq!(
        s.handle_line(r#"{"id":12,"method":"disturb","params":{"device":"mock-laser-01","channel":"lock.state","value":2}}"#).unwrap(),
        r#"{"id":12,"ok":false,"error":{"kind":"forbidden","message":"fault injection is not allowed on this server: it was started without fault injection","detail":{"Transport":"fault injection is not allowed on this server: it was started without fault injection"}}}"#
    );
}
