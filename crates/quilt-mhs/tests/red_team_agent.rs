//! Red team, round 3: the agent-facing surfaces under abuse, through their
//! public interfaces only — the MCP server and client (`quilt_mhs::mcp`),
//! the audit log (`quilt_mhs::audit`, feature `audit`) and the simulator's
//! exact preflight (`Lab::preflight`).
//!
//! Every test asserts the behaviour the documentation promises. A test
//! whose name begins with `x_` asserts the behaviour the surface *should*
//! have and fails on the defect it names; nothing here is weakened to
//! pass. Attacks that held are kept as they are, so a regression fails
//! here first.

use quilt_mhs::mcp::{
    McpClient, McpServer, McpTransport, StdioTransport, DISTURB_NOT_EXPOSED, PROTOCOL_VERSION,
};
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::mock::{JournalEntry, MockMHS};
use quilt_mhs::mhs::types::*;
use quilt_mhs::mhs::wire::MAX_LINE_BYTES;
use quilt_mhs::QuiltDeviceProfile;
use serde_json::{json, Value};
use std::io::{BufReader, Cursor};
use std::process::{Command as Process, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const ARM: &str = "mock-arm-01";
const THERMAL: &str = "mock-thermal-01";
const LASER: &str = "mock-laser-01";

fn id(name: &str) -> DeviceId {
    name.to_string()
}

fn f(x: f64) -> MhsValue {
    MhsValue::Float(x)
}

// ──────────────────────────────────────────────────────────────────────
// Helpers
// ──────────────────────────────────────────────────────────────────────

/// A JSON-RPC request line.
fn request_line(id: Value, method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

/// Send one request to the server and return the parsed response. A
/// request is always answered, so silence here is a failure of the test.
fn ask<C: MhsClient>(server: &mut McpServer<C>, id: Value, method: &str, params: Value) -> Value {
    let answered = server
        .handle_line(&request_line(id.clone(), method, params))
        .expect("a request is always answered");
    let response: Value = serde_json::from_str(&answered)
        .unwrap_or_else(|e| panic!("response is not JSON ({e}): {answered}"));
    assert_eq!(response["jsonrpc"], "2.0", "{answered}");
    assert_eq!(response["id"], id, "{answered}");
    assert!(
        response.get("result").is_some() != response.get("error").is_some(),
        "a response has exactly one of result and error: {answered}"
    );
    response
}

/// Call a tool and return the whole response.
fn call<C: MhsClient>(server: &mut McpServer<C>, name: &str, arguments: Value) -> Value {
    ask(
        server,
        json!(1),
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    )
}

/// The code of the JSON-RPC error a response carries.
fn rpc_error(response: &Value) -> i64 {
    assert!(response.get("result").is_none(), "{response}");
    let error = &response["error"];
    assert!(
        error["code"].is_i64() && error["message"].is_string(),
        "an error is {{code, message}}: {response}"
    );
    error["code"].as_i64().unwrap()
}

/// The error message of a JSON-RPC error response.
fn rpc_message(response: &Value) -> String {
    response["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("an error has a message: {response}"))
        .to_owned()
}

/// The text of a tool result, whatever `isError` says.
fn tool_text(response: &Value) -> String {
    let content = response["result"]["content"]
        .as_array()
        .unwrap_or_else(|| panic!("a tool result has a content array: {response}"));
    assert_eq!(content.len(), 1, "{response}");
    assert_eq!(content[0]["type"], "text", "{response}");
    content[0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("a text block has a string text: {response}"))
        .to_owned()
}

/// The decoded text of a successful tool result.
fn tool_ok<C: MhsClient>(server: &mut McpServer<C>, name: &str, arguments: Value) -> Value {
    let response = call(server, name, arguments);
    assert_eq!(response["result"]["isError"], false, "{response}");
    let text = tool_text(&response);
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("result text is not JSON ({e}): {text}"))
}

/// The `{kind, message}` of a tool result the device refused.
fn tool_refused<C: MhsClient>(
    server: &mut McpServer<C>,
    name: &str,
    arguments: Value,
) -> (String, String) {
    let response = call(server, name, arguments);
    assert_eq!(response["result"]["isError"], true, "{response}");
    let error: Value = serde_json::from_str(&tool_text(&response))
        .unwrap_or_else(|e| panic!("tool error is not JSON ({e}): {response}"));
    (
        error["kind"].as_str().unwrap().to_owned(),
        error["message"].as_str().unwrap().to_owned(),
    )
}

/// An in-memory connection: every request goes straight into the server
/// behind a box, so the type-erased path is exercised on the way.
struct InMemory {
    server: McpServer<Box<dyn MhsClient>>,
    next_id: u64,
}

impl McpTransport for InMemory {
    fn request(&mut self, method: &str, params: Value) -> MhsResult<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let answered = self
            .server
            .handle_line(&request_line(json!(id), method, params))
            .expect("a request is always answered");
        let response: Value = serde_json::from_str(&answered)
            .map_err(|e| MhsError::Transport(format!("test: response is not JSON: {e}")))?;
        if response.get("id") != Some(&json!(id)) {
            return Err(MhsError::Transport("test: response id mismatch".into()));
        }
        match (response.get("result"), response.get("error")) {
            (Some(result), None) => Ok(result.clone()),
            (None, Some(error)) => Err(MhsError::Transport(format!(
                "test: JSON-RPC error {}: {}",
                error["code"], error["message"]
            ))),
            _ => Err(MhsError::Transport(
                "test: response has neither result nor error".into(),
            )),
        }
    }
}

fn in_memory() -> McpClient<InMemory> {
    McpClient::new(InMemory {
        server: McpServer::new(Box::new(MockMHS::new()) as Box<dyn MhsClient>),
        next_id: 1,
    })
}

/// Number of journal entries that are not reads.
fn changes(journal: &[JournalEntry]) -> usize {
    journal
        .iter()
        .filter(|entry| !matches!(entry, JournalEntry::Read { .. }))
        .count()
}

/// A program of `steps` alternating writes on two channels of the bath
/// that carry no write-rate limit, as the `steps` JSON array.
fn steps_json(steps: usize) -> String {
    let mut text = String::new();
    for index in 0..steps {
        let (channel, value) = if index % 2 == 0 {
            ("pump.duty", "50")
        } else {
            ("bath.setpoint", "65.0")
        };
        text.push_str(&format!(
            r#"{{"device":"{THERMAL}","channel":"{channel}","value":{value}}},"#
        ));
    }
    // The trailing comma is only wrong for an empty program.
    if steps > 0 {
        text.pop();
    }
    text
}

/// The `tools/call` line that runs a program of `steps` writes.
fn program_line(steps: usize) -> String {
    format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"#,
            r#""name":"mhs_run_program","arguments":{{"steps":[{}]}}}}}}"#
        ),
        steps_json(steps)
    )
}

/// Every response line in `output`, parsed.
fn responses(output: &[u8]) -> Vec<Value> {
    String::from_utf8(output.to_vec())
        .expect("responses are UTF-8")
        .lines()
        .map(|line| serde_json::from_str(line).expect("a response line"))
        .collect()
}

// ═══════════════════════════════════════════════════════════════════════
// MCP: arguments
// ═══════════════════════════════════════════════════════════════════════

/// The module doc: an extra argument is `-32602`, checked before the
/// device is called. Every tool, with the offending member named.
#[test]
fn an_extra_argument_is_an_invalid_params_error_and_reaches_no_device() {
    let cases = [
        ("mhs_discover", "unexpected", json!({"unexpected": 1})),
        (
            "mhs_manifest",
            "channel",
            json!({"device": THERMAL, "channel": "bath.setpoint"}),
        ),
        (
            "mhs_read",
            "value",
            json!({"device": THERMAL, "channel": "bath.temperature", "value": 1}),
        ),
        (
            "mhs_write",
            "reason",
            json!({"device": THERMAL, "channel": "bath.setpoint", "value": 65, "reason": "why"}),
        ),
        (
            "mhs_run_program",
            "device",
            json!({"steps": [], "device": THERMAL}),
        ),
        (
            "mhs_run_program",
            "why",
            json!({"steps": [{"device": THERMAL, "channel": "pump.duty", "value": 50, "why": "x"}]}),
        ),
        (
            "mhs_abort",
            "channel",
            json!({"device": THERMAL, "reason": "why", "channel": "bath.setpoint"}),
        ),
        (
            "mhs_grant",
            "value",
            json!({"device": ARM, "channel": "gripper.cmd", "value": 1}),
        ),
        (
            "mhs_release_grant",
            "dt",
            json!({"device": ARM, "channel": "gripper.cmd", "dt": 1}),
        ),
        (
            "mhs_preflight",
            "steps",
            json!({"device": THERMAL, "channel": "bath.setpoint", "value": 65, "steps": []}),
        ),
        ("mhs_poll", "device", json!({"dt": 1, "device": THERMAL})),
    ];
    let mut server = McpServer::new(MockMHS::new());
    for (name, extra, arguments) in cases {
        let response = call(&mut server, name, arguments.clone());
        assert_eq!(rpc_error(&response), -32602, "{name} {arguments}");
        let message = rpc_message(&response);
        assert!(
            message.contains(&format!("unknown field `{extra}`")),
            "the message names the extra member: {message}"
        );
        assert!(message.contains(name), "{message}");
    }
    // Nothing reached the device: no write, no grant, no abort, no tick.
    let lab = server.client_mut();
    assert!(changes(&lab.journal) == 0, "{:?}", lab.journal);
    assert!(!lab.device(&id(ARM)).unwrap().is_latched());
    assert!(!lab.device(&id(THERMAL)).unwrap().is_latched());
    assert_eq!(lab.clock, 0.0);
}

/// The module doc: a tagged form such as `{"Float": 65.0}` is `-32602`
/// before the device is called, never stored as an object.
#[test]
fn a_tagged_value_is_refused_before_the_device_and_never_stored() {
    let tagged = [
        json!({"Float": 65.0}),
        json!({"Int": 65}),
        json!({"Str": "hot"}),
        json!({"Bool": true}),
        json!([65]),
        json!({}),
        json!({"Float": 65.0, "Int": 65}),
    ];
    let mut server = McpServer::new(MockMHS::new());
    for value in tagged {
        // A write.
        let response = call(
            &mut server,
            "mhs_write",
            json!({"device": THERMAL, "channel": "bath.setpoint", "value": value}),
        );
        assert_eq!(rpc_error(&response), -32602, "{value}");
        assert!(rpc_message(&response).contains("value"), "{response}");
        // A dry run.
        let response = call(
            &mut server,
            "mhs_preflight",
            json!({"device": THERMAL, "channel": "bath.setpoint", "value": value}),
        );
        assert_eq!(rpc_error(&response), -32602, "{value}");
        // The second step of a program: nothing of the program runs.
        let response = call(
            &mut server,
            "mhs_run_program",
            json!({"steps": [
                {"device": THERMAL, "channel": "pump.duty", "value": 50},
                {"device": THERMAL, "channel": "bath.setpoint", "value": value}
            ]}),
        );
        assert_eq!(rpc_error(&response), -32602, "{value}");
    }
    let lab = server.client_mut();
    assert!(changes(&lab.journal) == 0, "{:?}", lab.journal);
    assert_eq!(
        lab.read(&id(THERMAL), "bath.setpoint").unwrap().value,
        f(22.0)
    );
    assert_eq!(lab.read(&id(THERMAL), "pump.duty").unwrap().value, f(0.0));
}

/// A missing argument is `-32602` too, and names the member.
#[test]
fn a_missing_argument_is_an_invalid_params_error() {
    let mut server = McpServer::new(MockMHS::new());
    for (name, arguments, missing) in [
        ("mhs_manifest", json!({}), "device"),
        ("mhs_read", json!({"device": THERMAL}), "channel"),
        (
            "mhs_write",
            json!({"device": THERMAL, "channel": "bath.setpoint"}),
            "value",
        ),
        ("mhs_run_program", json!({}), "steps"),
        ("mhs_abort", json!({"device": THERMAL}), "reason"),
        ("mhs_grant", json!({"device": ARM}), "channel"),
        ("mhs_poll", json!({}), "dt"),
    ] {
        let response = call(&mut server, name, arguments.clone());
        assert_eq!(rpc_error(&response), -32602, "{name} {arguments}");
        let message = rpc_message(&response);
        assert!(
            message.contains(&format!("missing field `{missing}`")),
            "{message}"
        );
    }
    assert!(changes(&server.client_mut().journal) == 0);
}

// ═══════════════════════════════════════════════════════════════════════
// MCP: the line limit
// ═══════════════════════════════════════════════════════════════════════

/// 100 000 steps fit in a line under the limit, and the device runs
/// every one of them — through `handle_line`, which takes any length,
/// and through `serve`, which reads the line itself.
#[test]
fn a_program_of_100_000_steps_fits_the_line_limit_and_completes() {
    let line = program_line(100_000);
    assert!(
        line.len() < MAX_LINE_BYTES,
        "the line is {} bytes, the limit {MAX_LINE_BYTES}",
        line.len()
    );
    let receipt = json!({"accepted_steps": 100_000, "completed": true, "abort_reason": null});

    let started = Instant::now();
    let mut server = McpServer::new(MockMHS::new());
    let response: Value =
        serde_json::from_str(&server.handle_line(&line).expect("answered")).unwrap();
    assert_eq!(response["id"], 7);
    assert_eq!(response["result"]["isError"], false, "{response}");
    let text = tool_text(&response);
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), receipt);
    assert_eq!(server.client_mut().write_count(), 100_000);
    eprintln!(
        "100 000 steps through handle_line took {:?}",
        started.elapsed()
    );

    // The same line read by `serve` itself, then one more request.
    let started = Instant::now();
    let mut server = McpServer::new(MockMHS::new());
    let mut input = line.into_bytes();
    input.push(b'\n');
    input.extend_from_slice(request_line(json!(8), "ping", json!({})).as_bytes());
    input.push(b'\n');
    let mut output = Vec::new();
    server.serve(Cursor::new(input), &mut output).unwrap();
    let answered = responses(&output);
    assert_eq!(answered.len(), 2, "{} responses", answered.len());
    assert_eq!(answered[0]["id"], 7);
    assert_eq!(answered[0]["result"]["isError"], false, "{}", answered[0]);
    assert_eq!(
        serde_json::from_str::<Value>(&tool_text(&answered[0])).unwrap(),
        receipt
    );
    assert_eq!(answered[1]["id"], 8);
    assert_eq!(answered[1]["result"], json!({}));
    assert_eq!(server.client_mut().write_count(), 100_000);
    eprintln!("100 000 steps through serve took {:?}", started.elapsed());
}

/// A program whose line passes the limit is refused as a whole — `-32600`
/// with a null id, because the line was never parsed — nothing runs, and
/// the server keeps serving. The client that sent it gets a transport
/// fault carrying the server's reason.
#[test]
fn a_program_whose_line_passes_the_limit_is_refused_and_nothing_runs() {
    let steps = 300_000;
    let line = program_line(steps);
    assert!(line.len() > MAX_LINE_BYTES, "{} bytes", line.len());

    let mut server = McpServer::new(MockMHS::new());
    let mut input = line.into_bytes();
    input.push(b'\n');
    input.extend_from_slice(request_line(json!(9), "ping", json!({})).as_bytes());
    input.push(b'\n');
    let mut output = Vec::new();
    server.serve(Cursor::new(input), &mut output).unwrap();
    let answered = responses(&output);
    assert_eq!(answered.len(), 2, "{} responses", answered.len());
    assert_eq!(answered[0]["id"], Value::Null, "{}", answered[0]);
    assert_eq!(rpc_error(&answered[0]), -32600);
    assert!(rpc_message(&answered[0]).contains("longer than"));
    assert_eq!(answered[1]["id"], 9);
    assert_eq!(answered[1]["result"], json!({}));
    assert!(changes(&server.client_mut().journal) == 0);

    // The client side of the same exchange, reading the server's exact
    // refusal: a transport fault that carries the server's reason.
    let mut client = McpClient::new(StdioTransport::new(
        BufReader::new(Cursor::new(output)),
        Vec::new(),
    ));
    let commands: Vec<Command> = (0..steps)
        .map(|index| {
            let (channel, value) = if index % 2 == 0 {
                ("pump.duty", f(50.0))
            } else {
                ("bath.setpoint", f(65.0))
            };
            Command {
                device: id(THERMAL),
                channel: channel.to_string(),
                value,
            }
        })
        .collect();
    let error = client.run_program(commands).unwrap_err();
    assert!(
        matches!(&error, MhsError::Transport(m) if m.contains("-32600") && m.contains("longer than")),
        "{error:?}"
    );
}

/// One malformed step at the end of a long program: the whole program is
/// refused and nothing is written, however many good steps came before.
#[test]
fn a_malformed_last_step_runs_none_of_the_steps_before_it() {
    let tagged =
        format!(r#"{{"device":"{THERMAL}","channel":"bath.setpoint","value":{{"Float":1.0}}}}"#);
    let line = format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"#,
            r#""name":"mhs_run_program","arguments":{{"steps":[{},{}]"#,
            r#"}}}}}}"#
        ),
        steps_json(99_999),
        tagged
    );
    assert!(line.len() < MAX_LINE_BYTES);
    let mut server = McpServer::new(MockMHS::new());
    let response: Value = serde_json::from_str(&server.handle_line(&line).unwrap()).unwrap();
    assert_eq!(rpc_error(&response), -32602, "{response}");
    assert!(
        rpc_message(&response).contains("steps[99999]"),
        "{response}"
    );
    assert!(changes(&server.client_mut().journal) == 0);
}

/// A client refuses a step with no JSON spelling before it sends the
/// program, so a program with one unsendable step reaches no device.
#[test]
fn a_client_refuses_a_non_finite_step_before_sending_the_program() {
    let mut client = in_memory();
    let error = client
        .run_program(vec![
            Command {
                device: id(THERMAL),
                channel: "pump.duty".into(),
                value: f(50.0),
            },
            Command {
                device: id(THERMAL),
                channel: "bath.setpoint".into(),
                value: f(f64::NAN),
            },
        ])
        .unwrap_err();
    assert!(
        matches!(&error, MhsError::BadValue(m) if m.contains("step 1")),
        "{error:?}"
    );
    // Nothing of the program reached the device.
    assert_eq!(
        client.read(&id(THERMAL), "pump.duty").unwrap().value,
        f(0.0)
    );
    assert_eq!(
        client.read(&id(THERMAL), "bath.setpoint").unwrap().value,
        f(22.0)
    );
}

// ═══════════════════════════════════════════════════════════════════════
// MCP: the tool list and the handshake
// ═══════════════════════════════════════════════════════════════════════

/// There is no `mhs_disturb`: by any spelling it is an unknown tool
/// (`-32602`), as a method `disturb` is unknown (`-32601`), a
/// notification calling it is dropped, and nothing reaches the device.
#[test]
fn no_tool_or_method_reaches_disturb() {
    let mut server = McpServer::new(MockMHS::new());
    for name in [
        "mhs_disturb",
        "disturb",
        "mhs_inject_fault",
        "mhs_set_state",
    ] {
        let response = call(
            &mut server,
            name,
            json!({"device": LASER, "channel": "lock.state", "value": 2}),
        );
        assert_eq!(rpc_error(&response), -32602, "{name}");
        assert!(
            rpc_message(&response).starts_with(&format!("unknown tool `{name}`")),
            "{response}"
        );
    }
    let response = ask(
        &mut server,
        json!(1),
        "disturb",
        json!({"device": LASER, "channel": "lock.state", "value": 2}),
    );
    assert_eq!(rpc_error(&response), -32601);
    assert_eq!(
        server.handle_line(
            r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"mhs_disturb","arguments":{"device":"mock-laser-01","channel":"lock.state","value":2}}}"#
        ),
        None
    );
    // `tools/list` offers no such tool, under any description.
    let listed = ask(&mut server, json!(2), "tools/list", json!({}));
    let text = listed["result"]["tools"].to_string();
    assert!(!text.contains("disturb"), "{text}");
    assert!(changes(&server.client_mut().journal) == 0);

    // And the client refuses before anything is sent.
    let mut client = in_memory();
    let error = client
        .disturb(&id(LASER), "lock.state", f(2.0))
        .unwrap_err();
    assert_eq!(error, MhsError::Transport(DISTURB_NOT_EXPOSED.into()));
    assert_eq!(client.read(&id(LASER), "lock.state").unwrap().value, f(0.0));
}

/// `initialize` echoes a string `protocolVersion` and answers the default
/// for anything else — a number, null, an array, an object, or none.
#[test]
fn initialize_answers_the_default_version_unless_the_client_sent_a_string() {
    let mut server = McpServer::new(MockMHS::new());
    for params in [
        json!({"protocolVersion": 999}),
        json!({"protocolVersion": null}),
        json!({"protocolVersion": ["2025-06-18"]}),
        json!({"protocolVersion": {"version": "2025-06-18"}}),
        json!({"protocolVersion": true}),
        json!({}),
        json!({"capabilities": {}, "clientInfo": {"name": "x", "version": "0"}}),
    ] {
        let response = ask(&mut server, json!(1), "initialize", params.clone());
        assert_eq!(
            response["result"]["protocolVersion"], PROTOCOL_VERSION,
            "{params}"
        );
        assert_eq!(
            response["result"]["capabilities"],
            json!({"tools": {"listChanged": false}})
        );
        assert_eq!(response["result"]["serverInfo"]["name"], "quilt-mhs");
    }
    let response = ask(
        &mut server,
        json!(1),
        "initialize",
        json!({"protocolVersion": "2024-11-05"}),
    );
    assert_eq!(response["result"]["protocolVersion"], "2024-11-05");
}

// ═══════════════════════════════════════════════════════════════════════
// MCP: results
// ═══════════════════════════════════════════════════════════════════════

/// A sample's value is natural JSON — `22.0`, `65`, never `{"Float": …}` —
/// and an integer stays an integer across a write and a read.
#[test]
fn tool_results_carry_natural_values_never_the_tagged_form() {
    let mut server = McpServer::new(MockMHS::new());
    let read = tool_ok(
        &mut server,
        "mhs_read",
        json!({"device": THERMAL, "channel": "bath.temperature"}),
    );
    assert_eq!(
        read,
        json!({"device": THERMAL, "channel": "bath.temperature", "value": 22.0, "t": 0.0})
    );

    let written = tool_ok(
        &mut server,
        "mhs_write",
        json!({"device": THERMAL, "channel": "bath.setpoint", "value": 65}),
    );
    assert_eq!(written["value"], json!(65), "{written}");
    let written = tool_ok(
        &mut server,
        "mhs_write",
        json!({"device": THERMAL, "channel": "bath.setpoint", "value": 65.0}),
    );
    assert_eq!(written["value"], json!(65.0), "{written}");
    let read = tool_ok(
        &mut server,
        "mhs_read",
        json!({"device": THERMAL, "channel": "bath.setpoint"}),
    );
    assert_eq!(read["value"], json!(65.0));

    // Nothing any tool answers carries the tagged spelling.
    for (name, arguments) in [
        ("mhs_discover", json!({})),
        ("mhs_manifest", json!({"device": THERMAL})),
        (
            "mhs_read",
            json!({"device": THERMAL, "channel": "bath.setpoint"}),
        ),
        (
            "mhs_preflight",
            json!({"device": THERMAL, "channel": "bath.setpoint", "value": 65}),
        ),
        (
            "mhs_run_program",
            json!({"steps": [{"device": THERMAL, "channel": "pump.duty", "value": 50}]}),
        ),
        ("mhs_poll", json!({"dt": 1.5})),
        (
            "mhs_abort",
            json!({"device": THERMAL, "reason": "red team"}),
        ),
        (
            "mhs_grant",
            json!({"device": ARM, "channel": "gripper.cmd"}),
        ),
        (
            "mhs_release_grant",
            json!({"device": ARM, "channel": "gripper.cmd"}),
        ),
    ] {
        let response = call(&mut server, name, arguments);
        assert_eq!(response["result"]["isError"], false, "{name}: {response}");
        let text = tool_text(&response);
        for tagged in ["Float", "Int", "Str", "Bool", "Null"] {
            assert!(
                !text.contains(&format!("{{\"{tagged}\"")),
                "{name}: the result carries the tagged form: {text}"
            );
        }
    }
}

/// `mhs_poll` takes a number or one of the three non-finite spellings.
/// A numeric string is refused by the server (`-32602`); a bad number is
/// refused by the device (`not_monotonic`), and the clock stays where it
/// was.
#[test]
fn mhs_poll_refuses_a_numeric_string_and_the_device_a_bad_number() {
    let mut server = McpServer::new(MockMHS::new());
    for bad in [
        json!("5"),
        json!("5.0"),
        json!(" 1"),
        json!("one"),
        json!(true),
        json!(null),
        json!([1]),
    ] {
        let response = call(&mut server, "mhs_poll", json!({"dt": bad}));
        assert_eq!(rpc_error(&response), -32602, "{bad}");
        assert!(rpc_message(&response).contains("`dt`"), "{response}");
    }
    assert_eq!(rpc_error(&call(&mut server, "mhs_poll", json!({}))), -32602);

    for dt in [
        json!(-1),
        json!(0),
        json!(-0.0),
        json!("nan"),
        json!("NaN"),
        json!("INF"),
        json!("-Inf"),
    ] {
        let (kind, _) = tool_refused(&mut server, "mhs_poll", json!({"dt": dt}));
        assert_eq!(kind, "not_monotonic", "{dt}");
        assert_eq!(server.client_mut().clock, 0.0, "{dt}");
    }
    // A step that overflows the clock is refused, and the clock stays
    // finite where the accepted step left it.
    assert_eq!(
        tool_ok(&mut server, "mhs_poll", json!({"dt": 1e308})),
        json!(1e308)
    );
    let (kind, _) = tool_refused(&mut server, "mhs_poll", json!({"dt": 1e308}));
    assert_eq!(kind, "not_monotonic");
    assert_eq!(server.client_mut().clock, 1e308);
}

/// A blank reason is the device's to refuse, and it refuses it: the
/// result is a tool error `bad_value`, and the device is not latched. A
/// reason that says something is recorded verbatim, quotes and all.
#[test]
fn an_abort_with_a_blank_reason_is_refused_by_the_device_and_latches_nothing() {
    let mut server = McpServer::new(MockMHS::new());
    for reason in [json!(""), json!("   "), json!("\n\t "), json!("\u{a0}")] {
        let (kind, message) = tool_refused(
            &mut server,
            "mhs_abort",
            json!({"device": THERMAL, "reason": reason}),
        );
        assert_eq!(kind, "bad_value", "{reason:?}: {message}");
        assert!(!server
            .client_mut()
            .device(&id(THERMAL))
            .unwrap()
            .is_latched());
    }
    assert!(changes(&server.client_mut().journal) == 0);

    let reason = "line 1\nline 2 \"quoted\" \u{1f6a8}";
    let receipt = tool_ok(
        &mut server,
        "mhs_abort",
        json!({"device": THERMAL, "reason": reason}),
    );
    assert_eq!(receipt["reason"], reason);
    assert_eq!(receipt["latched"], true);
}

// ═══════════════════════════════════════════════════════════════════════
// MCP: a client on a connection that dies
// ═══════════════════════════════════════════════════════════════════════

/// A client over `StdioTransport` whose server dies mid-call gets a
/// `Transport` error, and gets it promptly — never a hang, never a panic.
/// Two timings of the death: before the request is written, and after
/// the server has read it.
#[test]
fn a_client_whose_server_dies_mid_call_reports_transport_and_does_not_hang() {
    for script in ["read line; kill -9 $$", "kill -9 $$"] {
        let mut child = match Process::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            // No shell to stand in for a dying server: nothing to prove.
            Err(_) => return,
        };
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let mut client = McpClient::new(StdioTransport::new(BufReader::new(stdout), stdin));
        let (sent, received) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = client.discover();
            let _ = sent.send(());
            result
        });
        received
            .recv_timeout(Duration::from_secs(10))
            .expect("the call returns although the server died");
        let result = worker.join().expect("the client does not panic");
        let error = result.expect_err("a dead server is an error");
        assert!(
            matches!(&error, MhsError::Transport(m)
                if m.contains("connection closed") || m.contains("Broken pipe")),
            "{script}: {error:?}"
        );
        let _ = child.wait();
    }
}

// ═══════════════════════════════════════════════════════════════════════
// MCP: an audited server, and the exact preflight behind it
// ═══════════════════════════════════════════════════════════════════════

/// The server serves an audited client like any other: every tool call
/// lands in the log under its own name, the log verifies, and a call the
/// server refuses before the device leaves no record at all.
#[test]
#[cfg(feature = "audit")]
fn every_tool_call_on_an_audited_server_is_recorded_and_the_log_verifies() {
    use quilt_mhs::audit::{AuditLog, AuditOp, Outcome};

    let calls: [(&str, Value, bool); 12] = [
        ("mhs_discover", json!({}), true),
        ("mhs_manifest", json!({"device": ARM}), true),
        (
            "mhs_read",
            json!({"device": THERMAL, "channel": "bath.temperature"}),
            true,
        ),
        (
            "mhs_write",
            json!({"device": THERMAL, "channel": "bath.setpoint", "value": 65}),
            true,
        ),
        (
            "mhs_write",
            json!({"device": THERMAL, "channel": "bath.setpoint", "value": 150}),
            false,
        ),
        (
            "mhs_run_program",
            json!({"steps": [{"device": THERMAL, "channel": "pump.duty", "value": 50}]}),
            true,
        ),
        (
            "mhs_grant",
            json!({"device": ARM, "channel": "gripper.cmd"}),
            true,
        ),
        (
            "mhs_write",
            json!({"device": ARM, "channel": "gripper.cmd", "value": 1}),
            true,
        ),
        (
            "mhs_release_grant",
            json!({"device": ARM, "channel": "gripper.cmd"}),
            true,
        ),
        ("mhs_poll", json!({"dt": 1}), true),
        (
            "mhs_preflight",
            json!({"device": THERMAL, "channel": "bath.setpoint", "value": 70}),
            true,
        ),
        (
            "mhs_abort",
            json!({"device": ARM, "reason": "red team"}),
            true,
        ),
    ];
    let mut server = McpServer::new(AuditLog::new(MockMHS::new()));
    for (name, arguments, succeeds) in &calls {
        let response = call(&mut server, name, arguments.clone());
        assert_eq!(
            response["result"]["isError"], !succeeds,
            "{name}: {response}"
        );
    }
    // Refused by the server before the device: no record.
    for (name, arguments) in [
        (
            "mhs_disturb",
            json!({"device": LASER, "channel": "lock.state", "value": 2}),
        ),
        (
            "mhs_write",
            json!({"device": THERMAL, "channel": "bath.setpoint", "value": {"Float": 65}}),
        ),
    ] {
        assert_eq!(rpc_error(&call(&mut server, name, arguments)), -32602);
    }

    let log = server.client_mut();
    assert_eq!(log.records().len(), calls.len());
    assert_eq!(log.verify(), Ok(()));
    let names: Vec<&str> = log
        .records()
        .iter()
        .map(|record| match &record.op {
            AuditOp::Discover => "mhs_discover",
            AuditOp::Manifest { .. } => "mhs_manifest",
            AuditOp::Read { .. } => "mhs_read",
            AuditOp::Write { .. } => "mhs_write",
            AuditOp::RunProgram { .. } => "mhs_run_program",
            AuditOp::Abort { .. } => "mhs_abort",
            AuditOp::HoldGrant { .. } => "mhs_grant",
            AuditOp::ReleaseGrant { .. } => "mhs_release_grant",
            AuditOp::Poll { .. } => "mhs_poll",
            AuditOp::Preflight { .. } => "mhs_preflight",
            AuditOp::Disturb { .. } => "mhs_disturb",
        })
        .collect();
    let expected: Vec<&str> = calls.iter().map(|(name, _, _)| *name).collect();
    assert_eq!(names, expected);
    // The refused write is recorded as the error the device gave.
    assert!(matches!(
        &log.records()[4].outcome,
        Outcome::Err { kind, .. } if kind == "safety_violation"
    ));
    // And no tool reached `disturb`: not in the log, not on the device.
    assert!(log
        .records()
        .iter()
        .all(|record| !matches!(record.op, AuditOp::Disturb { .. })));
    assert!(!log
        .inner()
        .journal
        .iter()
        .any(|entry| matches!(entry, JournalEntry::Disturb { .. })));
}

/// Behind a box, over the tool and over a client, the lab's exact
/// preflight is what answers: the latch and the write-rate window are
/// visible, where the manifest-only default would say "accepted".
#[test]
fn the_labs_exact_preflight_is_what_the_mcp_tool_and_client_see_behind_a_box() {
    let mut client = in_memory();
    // The write-rate window: the lab sees it.
    client.write(&id(ARM), "joint1.target", f(10.0)).unwrap();
    let too_soon = client
        .preflight(&id(ARM), "joint1.target", f(20.0))
        .unwrap();
    assert!(!too_soon.accepted, "{too_soon:?}");
    assert_eq!(too_soon.violations.len(), 1);
    assert!(too_soon.violations[0].contains("rate"), "{too_soon:?}");
    // The latch: the lab answers `Aborted`, exactly as the write does.
    client.abort(&id(THERMAL), "red team").unwrap();
    let error = client
        .preflight(&id(THERMAL), "bath.setpoint", f(65.0))
        .unwrap_err();
    assert!(
        matches!(&error, MhsError::Aborted(reason) if reason == "red team"),
        "{error:?}"
    );
    let error = client
        .write(&id(THERMAL), "bath.setpoint", f(65.0))
        .unwrap_err();
    assert!(matches!(error, MhsError::Aborted(_)), "{error:?}");

    // The same server, asked directly through the tool.
    let server = &mut client.transport_mut().server;
    let (kind, _) = tool_refused(
        server,
        "mhs_preflight",
        json!({"device": THERMAL, "channel": "bath.setpoint", "value": 65}),
    );
    assert_eq!(kind, "aborted");
    let report = tool_ok(
        server,
        "mhs_preflight",
        json!({"device": ARM, "channel": "gripper.cmd", "value": 1}),
    );
    assert_eq!(
        report,
        json!({"accepted": true, "violations": [], "requires_grant": true})
    );
}

// ═══════════════════════════════════════════════════════════════════════
// Preflight: the lab's exact answer
// ═══════════════════════════════════════════════════════════════════════

/// A latched lab answers `Aborted` — the question has no answer on a
/// device that refuses everything — until an operator clears the latch;
/// then the report is back, on the parked channels the abort left.
#[test]
fn a_latched_lab_answers_aborted_until_an_operator_clears_the_latch() {
    let mut lab = MockMHS::new();
    lab.write(&id(THERMAL), "bath.setpoint", f(65.0)).unwrap();
    lab.abort(&id(THERMAL), "red team").unwrap();
    for value in [f(65.0), f(150.0), f(f64::NAN)] {
        let error = lab
            .preflight(&id(THERMAL), "bath.setpoint", value.clone())
            .unwrap_err();
        assert!(
            matches!(&error, MhsError::Aborted(reason) if reason == "red team"),
            "{value:?}: {error:?}"
        );
    }
    // A preflight on a latched device leaves the latch and the state alone.
    assert!(lab.device(&id(THERMAL)).unwrap().is_latched());
    assert_eq!(
        lab.read(&id(THERMAL), "bath.setpoint").unwrap().value,
        f(0.0)
    );

    // The operator clears the latch: the report is back, and the abort
    // parked the setpoint where a dry run now sees it.
    lab.clear_abort(&id(THERMAL)).unwrap();
    let report = lab
        .preflight(&id(THERMAL), "bath.setpoint", f(0.0))
        .unwrap();
    assert!(report.accepted, "{report:?}");
    let report = lab
        .preflight(&id(THERMAL), "bath.setpoint", f(150.0))
        .unwrap();
    assert!(!report.accepted, "{report:?}");
    assert!(report.violations[0].contains("range"), "{report:?}");
}

/// The write-rate window is part of the lab's answer, exactly as it is
/// part of the write's; a dry run neither uses the window up nor opens it.
#[test]
fn the_write_rate_window_is_in_the_labs_answer_and_a_dry_run_leaves_it_alone() {
    let mut lab = MockMHS::new();
    lab.write(&id(ARM), "joint1.target", f(10.0)).unwrap();
    for value in [f(20.0), MhsValue::Int(20), f(150.0)] {
        let report = lab
            .preflight(&id(ARM), "joint1.target", value.clone())
            .unwrap();
        assert!(!report.accepted, "{value:?}: {report:?}");
        // The envelope before the rate: 150 is refused for the range.
        let needle = if value.as_f64() == Some(150.0) {
            "range"
        } else {
            "rate"
        };
        assert_eq!(report.violations.len(), 1, "{report:?}");
        assert!(report.violations[0].contains(needle), "{report:?}");
    }
    // The dry run was not a write: the window is as the write left it,
    // and a refused write is not a write either.
    assert_eq!(lab.write_count(), 1);
    assert!(matches!(
        lab.write(&id(ARM), "joint1.target", f(20.0)),
        Err(MhsError::SafetyViolation(_, why)) if why.contains("rate")
    ));
    assert_eq!(lab.write_count(), 1);
    // Once the window has passed, the dry run and the write agree again.
    lab.poll(0.2).unwrap();
    let report = lab.preflight(&id(ARM), "joint1.target", f(20.0)).unwrap();
    assert!(report.accepted, "{report:?}");
    assert!(lab.write(&id(ARM), "joint1.target", f(20.0)).is_ok());
    assert_eq!(lab.write_count(), 2);
    // And the window starts again from the write that was accepted.
    let report = lab.preflight(&id(ARM), "joint1.target", f(30.0)).unwrap();
    assert!(!report.accepted, "{report:?}");
}

/// With a grant held, a destructive channel is still `requires_grant` —
/// the channel is destructive whatever the transport holds — and the
/// envelope still comes before the interlock.
#[test]
fn a_grant_on_a_destructive_channel_keeps_requires_grant_and_the_envelope_first() {
    let mut lab = MockMHS::new();
    lab.hold_grant(&id(ARM), "gripper.cmd").unwrap();
    let report = lab.preflight(&id(ARM), "gripper.cmd", f(1.0)).unwrap();
    assert_eq!(
        report,
        PreflightReport {
            accepted: true,
            violations: Vec::new(),
            requires_grant: true,
        }
    );
    let report = lab.preflight(&id(ARM), "gripper.cmd", f(1.5)).unwrap();
    assert!(!report.accepted && report.requires_grant, "{report:?}");
    assert!(report.violations[0].contains("range"), "{report:?}");
    // The grant unlocks the write, not a bad value.
    assert!(lab.write(&id(ARM), "gripper.cmd", f(1.0)).is_ok());
    assert!(matches!(
        lab.write(&id(ARM), "gripper.cmd", f(1.5)),
        Err(MhsError::SafetyViolation(_, _))
    ));
    // The laser requires no grant for anything: `requires_grant` is false.
    let report = lab.preflight(&id(LASER), "piezo.target", f(50.0)).unwrap();
    assert!(report.accepted && !report.requires_grant, "{report:?}");
}

/// `QuiltDeviceProfile` does not override `preflight`, so the default
/// answers from the manifest: a boolean on the destructive `engine.scram`
/// is accepted with a grant required.
#[test]
fn the_default_preflight_of_a_quilt_profile_accepts_a_bool_on_the_scram_with_a_grant_required() {
    let mut profile = QuiltDeviceProfile::demo("quilt-red-team");
    let report = profile
        .preflight(&id("quilt-red-team"), "engine.scram", MhsValue::Bool(true))
        .unwrap();
    assert!(report.accepted, "{report:?}");
    assert!(report.requires_grant, "{report:?}");
    assert!(report.violations.is_empty(), "{report:?}");
    // The wrong kind is refused, and so is an unknown device.
    let report = profile
        .preflight(&id("quilt-red-team"), "engine.scram", f(1.0))
        .unwrap();
    assert!(!report.accepted, "{report:?}");
    assert!(matches!(
        profile.preflight(&id("quilt-nope"), "engine.scram", MhsValue::Bool(true)),
        Err(MhsError::Unknown(_))
    ));
}

/// A box forwards `preflight` to the lab inside it rather than falling
/// back to the default: the latch and the write-rate window stay visible.
#[test]
fn a_boxed_lab_keeps_its_exact_preflight() {
    let mut boxed: Box<dyn MhsClient> = Box::new(MockMHS::new());
    boxed.write(&id(ARM), "joint1.target", f(10.0)).unwrap();
    let report = boxed.preflight(&id(ARM), "joint1.target", f(20.0)).unwrap();
    assert!(!report.accepted, "{report:?}");
    boxed.abort(&id(THERMAL), "red team").unwrap();
    assert!(matches!(
        boxed.preflight(&id(THERMAL), "bath.setpoint", f(65.0)),
        Err(MhsError::Aborted(_))
    ));
}

// ═══════════════════════════════════════════════════════════════════════
// Audit (feature `audit`)
// ═══════════════════════════════════════════════════════════════════════

#[cfg(feature = "audit")]
mod audit {
    use super::{f, id, ARM, LASER, THERMAL};
    use quilt_mhs::audit::{AuditError, AuditLog, AuditOp, Outcome};
    use quilt_mhs::mhs::client::MhsClient;
    use quilt_mhs::mhs::mock::{JournalEntry, MockMHS};
    use quilt_mhs::mhs::types::{Command, MhsError};
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::time::{Duration, Instant};

    /// The session every audit test reads: one call per method.
    fn session(log: &mut AuditLog<MockMHS>) {
        log.discover().unwrap();
        log.read(&id(THERMAL), "bath.temperature").unwrap();
        log.write(&id(THERMAL), "bath.setpoint", f(65.0)).unwrap();
        assert!(log.write(&id(THERMAL), "bath.setpoint", f(150.0)).is_err());
        log.hold_grant(&id(ARM), "gripper.cmd").unwrap();
        log.write(&id(ARM), "gripper.cmd", f(1.0)).unwrap();
        log.abort(&id(ARM), "red team").unwrap();
        log.poll(1.0).unwrap();
        log.disturb(&id(LASER), "lock.state", f(2.0)).unwrap();
        log.preflight(&id(THERMAL), "bath.setpoint", f(70.0))
            .unwrap();
        log.run_program(vec![Command {
            device: id(THERMAL),
            channel: "pump.duty".into(),
            value: f(50.0),
        }])
        .unwrap();
    }

    fn session_log() -> AuditLog<MockMHS> {
        let mut log = AuditLog::new(MockMHS::new());
        session(&mut log);
        log
    }

    fn load(text: &str) -> Result<AuditLog<MockMHS>, AuditError> {
        AuditLog::<MockMHS>::from_jsonl(text)
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The content of a log, without the wall clock and the hashes: what
    /// two recordings of the same session must share.
    fn content(log: &AuditLog<MockMHS>) -> Vec<(u64, AuditOp, Outcome)> {
        log.records()
            .iter()
            .map(|record| (record.seq, record.op.clone(), record.outcome.clone()))
            .collect()
    }

    /// A copy of `text` stamped with a wall clock `offset_ms` later,
    /// re-chained with the documented recipe so that it is a consistent
    /// log again — what the same session looks like on another machine.
    fn restamped(text: &str, offset_ms: u128) -> String {
        let mut prev = [0u8; 32];
        let mut out = String::new();
        for line in text.lines() {
            let mut value: Value = serde_json::from_str(line).expect("a line is JSON");
            let wall_ms = value["wall_ms"]
                .as_number()
                .and_then(serde_json::Number::as_u128)
                .expect("wall_ms is a number");
            value["wall_ms"] = json!(wall_ms + offset_ms);
            value["prev_hash"] = json!(hex(&prev));
            let hashed = serde_json::to_string(&json!({
                "seq": value["seq"],
                "wall_ms": value["wall_ms"],
                "op": value["op"],
                "outcome": value["outcome"],
                "prev_hash": value["prev_hash"],
            }))
            .unwrap();
            let digest: [u8; 32] = Sha256::digest(hashed.as_bytes()).into();
            value["hash"] = json!(hex(&digest));
            out.push_str(&value.to_string());
            out.push('\n');
            prev = digest;
        }
        out
    }

    /// The same line with its members in the opposite order.
    fn reversed(line: &str) -> String {
        let keys = ["op", "outcome", "prev_hash", "seq", "wall_ms", "hash"];
        let starts: Vec<usize> = keys
            .iter()
            .map(|key| line.find(&format!("\"{key}\":")).expect("a member"))
            .collect();
        let mut members: Vec<&str> = Vec::new();
        for (index, start) in starts.iter().enumerate() {
            let end = starts.get(index + 1).copied().unwrap_or(line.len() - 1);
            members.push(line[*start..end].trim_end_matches(','));
        }
        members.reverse();
        format!("{{{}}}", members.join(","))
    }

    /// The same line twice — appended, or dropped in the middle — is a
    /// record out of place, and the log does not load.
    #[test]
    fn a_duplicated_line_is_refused_wherever_it_stands() {
        let text = session_log().to_jsonl();
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines.len() >= 5);
        let len = lines.len();
        for (at, duplicate) in [(len, 0), (len, len - 1), (0, 1), (2, 0), (2, 2), (2, 1)] {
            let mut edited = lines.clone();
            edited.insert(at, lines[duplicate]);
            let joined = edited.iter().map(|l| format!("{l}\n")).collect::<String>();
            match load(&joined) {
                Err(AuditError::Gap { expected, found }) => {
                    // The duplicate stands at `at`; a gap is reported
                    // there, or one record later when the duplicate's own
                    // number happens to fit the slot it landed in.
                    assert!(
                        expected == at as u64 + 1 || expected == at as u64 + 2,
                        "line {} at {}: {expected}/{found}",
                        duplicate + 1,
                        at + 1
                    );
                    assert_eq!(
                        found,
                        duplicate as u64 + 1,
                        "line {} at {}",
                        duplicate + 1,
                        at + 1
                    );
                }
                other => panic!("a duplicated line must not load ({other:?})"),
            }
        }
    }

    /// A `seq` that is not an unsigned integer, or a `wall_ms` that is
    /// not one, is not a record: the log is malformed and does not load.
    #[test]
    fn a_float_seq_or_a_clock_that_is_not_a_number_is_malformed() {
        let text = session_log().to_jsonl();
        let first = text.lines().next().unwrap().to_owned();
        let member = |line: &str, key: &str| -> String {
            let value: Value = serde_json::from_str(line).unwrap();
            value[key].to_string()
        };
        let wall_ms = member(&first, "wall_ms");
        let cases = [
            r#""seq":1.0,"#,
            r#""seq":"1","#,
            r#""seq":-1,"#,
            r#""seq":1e0,"#,
            r#""seq":null,"#,
        ]
        .map(|seq| first.replace(r#""seq":1,"#, seq));
        let clocks = [
            format!(r#""wall_ms":"{wall_ms}","#),
            r#""wall_ms":1.5,"#.to_owned(),
            r#""wall_ms":-1,"#.to_owned(),
            r#""wall_ms":null,"#.to_owned(),
            format!(r#""wall_ms":{wall_ms}.0,"#),
        ]
        .map(|clock| first.replace(&format!(r#""wall_ms":{wall_ms},"#), &clock));
        assert_eq!(member(&first, "seq"), "1");
        for edited in cases.into_iter().chain(clocks) {
            assert_ne!(edited, first, "the edit must change the line");
            match load(&format!("{edited}\n")) {
                Err(AuditError::Malformed(message)) => {
                    assert!(message.starts_with("line 1:"), "{message}")
                }
                other => panic!("expected Malformed, got {other:?}"),
            }
        }
    }

    /// An empty log is a log: it loads, it is empty, and its head is the
    /// zero a first record's `prev_hash` carries. A blank line is not a
    /// record, so text that is only blank lines is malformed.
    #[test]
    fn an_empty_log_loads_as_an_empty_log_with_the_zero_head() {
        let log = load("").unwrap();
        assert!(log.records().is_empty());
        assert_eq!(log.head(), [0u8; 32]);
        assert_eq!(log.verify(), Ok(()));
        assert_eq!(log.to_jsonl(), "");
        for blank in ["\n", "\n\n\n", "  \n"] {
            assert!(
                matches!(load(blank), Err(AuditError::Malformed(_))),
                "{blank:?}"
            );
        }
    }

    /// 10 000 records verify in well under two seconds, even in a debug
    /// build: the chain is walked once.
    #[test]
    fn ten_thousand_records_verify_in_under_two_seconds() {
        let mut log = AuditLog::new(MockMHS::new());
        for _ in 0..10_000 {
            log.read(&id(THERMAL), "bath.temperature").unwrap();
        }
        assert_eq!(log.records().len(), 10_000);
        let started = Instant::now();
        assert_eq!(log.verify(), Ok(()));
        let took = started.elapsed();
        eprintln!("verifying 10 000 records took {took:?}");
        assert!(
            took < Duration::from_secs(2),
            "10 000 records took {took:?} to verify"
        );
        // The text round-trips too.
        let started = Instant::now();
        let text = log.to_jsonl();
        let loaded = load(&text).unwrap();
        assert_eq!(loaded.records().len(), 10_000);
        assert_eq!(loaded.verify(), Ok(()));
        eprintln!(
            "writing and loading 10 000 records took {:?}",
            started.elapsed()
        );
    }

    /// A pinned head that is not the log's is an error, even when the log
    /// is another recording of the same session — the head covers the
    /// wall clock, which is the one thing two recordings do not share.
    #[test]
    fn the_wrong_pinned_head_is_an_error_even_for_the_same_session() {
        let log = session_log();
        let text = log.to_jsonl();
        let elsewhere = load(&restamped(&text, 1_000_000)).unwrap();
        assert_eq!(content(&elsewhere), content(&log), "the same session");
        let error = log.verify_against(&elsewhere.head()).unwrap_err();
        assert!(matches!(&error, AuditError::Verify(why) if why.contains("pinned")));
        assert!(matches!(
            log.verify_against(&[0u8; 32]),
            Err(AuditError::Verify(_))
        ));
        assert_eq!(log.verify_against(&log.head()), Ok(()));
    }

    /// The chain is over the canonical form of the content: the same
    /// session, stamped with another wall clock and re-chained, loads and
    /// verifies, and differs from the first recording in nothing but the
    /// wall clock and the hashes. Reformatting a line — whitespace, the
    /// order of members — changes nothing either.
    #[test]
    fn the_same_session_on_another_clock_differs_only_in_wall_clock_and_hashes() {
        let log = session_log();
        let text = log.to_jsonl();
        let elsewhere = load(&restamped(&text, 1_000_000)).unwrap();
        assert_eq!(elsewhere.verify(), Ok(()));
        assert_eq!(content(&elsewhere), content(&log));
        assert_ne!(elsewhere.head(), log.head());
        for (here, there) in log.records().iter().zip(elsewhere.records()) {
            assert_eq!(there.wall_ms, here.wall_ms + 1_000_000);
            assert_ne!(there.hash, here.hash);
        }

        let padded = text
            .lines()
            .map(|line| format!(" {line} "))
            .collect::<Vec<_>>()
            .join("\n");
        let loaded = load(&padded).unwrap();
        assert_eq!(loaded.records(), log.records());
        let reordered = text.lines().map(reversed).collect::<Vec<_>>().join("\n");
        let first = text.lines().next().unwrap();
        assert!(
            reversed(first).ends_with(r#""op":"Discover"}"#),
            "{}",
            reversed(first)
        );
        let loaded = load(&reordered).unwrap();
        assert_eq!(loaded.records(), log.records());
    }

    /// `preflight` passes through the log unchanged — the exact answer of
    /// the lab behind it, an `Aborted` included — and is recorded with
    /// the answer that was given.
    #[test]
    fn preflight_passes_through_the_log_unchanged_and_is_recorded() {
        let mut log = AuditLog::new(MockMHS::new());
        let mut bare = MockMHS::new();
        log.write(&id(ARM), "joint1.target", f(10.0)).unwrap();
        bare.write(&id(ARM), "joint1.target", f(10.0)).unwrap();
        let through = log.preflight(&id(ARM), "joint1.target", f(20.0));
        let direct = bare.preflight(&id(ARM), "joint1.target", f(20.0));
        assert_eq!(through, direct);
        assert_eq!(log.records().len(), 2, "the write and the dry run");
        assert!(matches!(
            &log.records()[1].op,
            AuditOp::Preflight { device, channel, value }
                if device == ARM && channel == "joint1.target" && *value == f(20.0)
        ));
        assert!(matches!(
            &log.records()[1].outcome,
            Outcome::Ok(v) if v["accepted"] == false
        ));
        // The dry run touched nothing on the device.
        assert_eq!(log.inner().write_count(), 1);
        // A latched device: the error passes through and is recorded.
        log.abort(&id(ARM), "red team").unwrap();
        bare.abort(&id(ARM), "red team").unwrap();
        let through = log.preflight(&id(ARM), "joint1.target", f(20.0));
        let direct = bare.preflight(&id(ARM), "joint1.target", f(20.0));
        assert_eq!(through, direct);
        assert!(matches!(
            &log.records()[3].outcome,
            Outcome::Err { kind, .. } if kind == "aborted"
        ));
        assert_eq!(log.verify(), Ok(()));
    }

    /// `disturb` on a wrapped lab is recorded under its own name AND
    /// journaled on the lab: the log and the flight recorder both show
    /// that the world, not a command, changed the channel.
    #[test]
    fn disturb_on_a_wrapped_lab_is_recorded_and_journaled() {
        let mut log = AuditLog::new(MockMHS::new());
        let sample = log.disturb(&id(LASER), "lock.state", f(2.0)).unwrap();
        assert_eq!(sample.value, f(2.0));
        assert!(matches!(
            &log.records()[0].op,
            AuditOp::Disturb { device, channel, value }
                if device == LASER && channel == "lock.state" && *value == f(2.0)
        ));
        assert_eq!(
            log.records()[0].outcome,
            Outcome::Ok(json!({
                "device": LASER, "channel": "lock.state", "value": 2.0, "t": 0.0
            }))
        );
        assert_eq!(log.inner().write_count(), 0, "a disturbance is not a write");
        assert_eq!(
            log.inner()
                .journal
                .iter()
                .filter(|entry| matches!(entry, JournalEntry::Disturb { .. }))
                .count(),
            1
        );
        assert_eq!(log.verify(), Ok(()));
        // A disturbance the device refuses is recorded as the refusal, and
        // leaves no trace on the device.
        let error = log
            .disturb(&id(LASER), "lock.state", f(f64::NAN))
            .unwrap_err();
        assert!(matches!(error, MhsError::BadValue(_)));
        assert!(matches!(
            &log.records()[1].outcome,
            Outcome::Err { kind, .. } if kind == "bad_value"
        ));
        assert_eq!(log.inner().journal.len(), 1, "nothing reached the device");
    }
}
