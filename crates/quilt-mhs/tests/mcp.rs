//! The MCP server (`mcp`), proven five ways. **Differentially**: the
//! conformance suite run over an [`McpClient`] produces exactly the report
//! it produces against `MockMHS` directly, every check and every detail
//! string — over an in-memory connection and over a real pipe. **By the
//! protocol**: the handshake, the tool list and every tool answer what the
//! module docs say they answer; the docs' own example lines are fed to the
//! server. **By error round trip**: each of the seven `MhsError` kinds
//! provoked through MCP comes back as the variant with the payloads the
//! direct call returns. **By abuse**: a server fed garbage answers a
//! JSON-RPC error and never panics. **Over a real pipe**: a server on a
//! thread writes nothing to its output but JSON-RPC lines.

use quilt_mhs::mcp::{
    McpClient, McpServer, McpTransport, RpcError, SampleJson, StdioTransport, Tool, ToolError,
    DISTURB_NOT_EXPOSED, PROTOCOL_VERSION,
};
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::conformance::{all_pass, report, run_conformance};
use quilt_mhs::mhs::mock::MockMHS;
use quilt_mhs::mhs::types::*;
use quilt_mhs::mhs::wire::MAX_LINE_BYTES;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Cursor, ErrorKind, Read, Write};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;

const ARM: &str = "mock-arm-01";
const THERMAL: &str = "mock-thermal-01";
const INCUBATOR: &str = "mock-incubator-01";
const MICROSCOPE: &str = "mock-microscope-01";
const LASER: &str = "mock-laser-01";

fn id(name: &str) -> DeviceId {
    name.to_string()
}

// ──────────────────────────────────────────────────────────────────────
// Helpers
// ──────────────────────────────────────────────────────────────────────

/// A server over a fresh mock lab.
fn fresh() -> McpServer<MockMHS> {
    McpServer::new(MockMHS::new())
}

/// A JSON-RPC request line.
fn line(id: Value, method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

/// Send one request and return the parsed response. A request is always
/// answered, so silence here is a failure of the test, not a result.
fn ask(server: &mut McpServer<MockMHS>, id: Value, method: &str, params: Value) -> Value {
    let answered = server
        .handle_line(&line(id.clone(), method, params))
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

/// The text of a tool result, whatever `isError` says.
fn text_of(response: &Value) -> String {
    let content = response["result"]["content"]
        .as_array()
        .unwrap_or_else(|| panic!("a tool result has a content array: {response}"));
    assert_eq!(content.len(), 1, "{response}");
    assert_eq!(content[0]["type"], "text", "{response}");
    content[0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("a text block has a string text: {response}"))
        .to_string()
}

/// The text of a successful tool result.
fn text(response: &Value) -> String {
    assert_eq!(response["result"]["isError"], false, "{response}");
    text_of(response)
}

/// Call a tool on a server and return the whole response.
fn call(server: &mut McpServer<MockMHS>, name: &str, arguments: Value) -> Value {
    ask(
        server,
        json!(1),
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    )
}

/// Call a tool that succeeds, and return its decoded result.
fn tool(server: &mut McpServer<MockMHS>, name: &str, arguments: Value) -> Value {
    let text = text(&call(server, name, arguments));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("result text is not JSON ({e}): {text}"))
}

/// Call a tool that must answer `isError: true`, and return the error.
fn tool_error(server: &mut McpServer<MockMHS>, name: &str, arguments: Value) -> ToolError {
    let response = call(server, name, arguments);
    assert_eq!(response["result"]["isError"], true, "{response}");
    let text = text_of(&response);
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("tool error is not {{kind, message}} ({e}): {text}"))
}

/// The JSON-RPC error a response carries.
fn rpc_error(response: &Value) -> RpcError {
    assert!(response.get("result").is_none(), "{response}");
    serde_json::from_value(response["error"].clone())
        .unwrap_or_else(|e| panic!("error is not {{code, message}} ({e}): {response}"))
}

/// What the device behind the server holds on a channel.
fn held(server: &mut McpServer<MockMHS>, device: &str, channel: &str) -> MhsValue {
    server
        .client_mut()
        .read(&id(device), channel)
        .unwrap()
        .value
}

// ──────────────────────────────────────────────────────────────────────
// An in-memory connection: every request goes straight into the server
// ──────────────────────────────────────────────────────────────────────

/// The client end of an in-memory connection to a [`McpServer`]. No threads:
/// `request` hands the server the line a real transport would write, and
/// reads back the line it would answer.
struct InMemory<C: MhsClient> {
    server: McpServer<C>,
    next_id: u64,
}

impl<C: MhsClient> InMemory<C> {
    fn new(client: C) -> Self {
        InMemory {
            server: McpServer::new(client),
            next_id: 1,
        }
    }
}

impl<C: MhsClient> McpTransport for InMemory<C> {
    fn request(&mut self, method: &str, params: Value) -> MhsResult<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let answered = self
            .server
            .handle_line(&line(json!(id), method, params))
            .expect("a request is always answered");
        let response: Value = serde_json::from_str(&answered)
            .map_err(|e| MhsError::Transport(format!("mcp: response is not JSON: {e}")))?;
        if response["id"] != id {
            return Err(MhsError::Transport("mcp: response id mismatch".into()));
        }
        match (response.get("result"), response.get("error")) {
            (Some(result), None) => Ok(result.clone()),
            (None, Some(error)) => Err(MhsError::Transport(format!(
                "mcp: JSON-RPC error {}: {}",
                error["code"], error["message"]
            ))),
            _ => Err(MhsError::Transport(
                "mcp: response has neither result nor error".into(),
            )),
        }
    }
}

/// A client behind the server that refuses exactly one thing the mock
/// supports, to prove that a transport error crosses MCP unchanged — and
/// that the server serves any `MhsClient`, not just the mock.
struct NoPoll(MockMHS);

impl MhsClient for NoPoll {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.0.discover()
    }
    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.0.manifest(device)
    }
    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.0.read(device, channel)
    }
    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        self.0.write(device, channel, value)
    }
    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        self.0.run_program(steps)
    }
    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        self.0.abort(device, reason)
    }
    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.0.hold_grant(device, channel)
    }
    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.0.release_grant(device, channel)
    }
    fn poll(&mut self, _dt: f64) -> MhsResult<f64> {
        Err(MhsError::Transport(
            "poll unsupported on this transport".into(),
        ))
    }
}

// ──────────────────────────────────────────────────────────────────────
// 1. The handshake
// ──────────────────────────────────────────────────────────────────────

#[test]
fn initialize_declares_the_server_and_echoes_the_protocol_version() {
    let mut server = fresh();
    let response = ask(
        &mut server,
        json!(1),
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": { "roots": { "listChanged": false } },
            "clientInfo": { "name": "probe", "version": "0" }
        }),
    );
    assert_eq!(
        response,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "quilt-mhs", "version": env!("CARGO_PKG_VERSION") }
            }
        })
    );

    // Whatever version a client asks for, it is told that version: a client
    // that speaks another dialect decides for itself whether to continue.
    let other = ask(
        &mut server,
        json!(2),
        "initialize",
        json!({ "protocolVersion": "2024-11-05" }),
    );
    assert_eq!(other["result"]["protocolVersion"], "2024-11-05");

    // No version, or one that is not a string: the server's own.
    for params in [
        json!({}),
        json!({ "protocolVersion": 20250618 }),
        json!({ "protocolVersion": null }),
    ] {
        let response = ask(&mut server, json!(3), "initialize", params.clone());
        assert_eq!(
            response["result"]["protocolVersion"], PROTOCOL_VERSION,
            "{params}"
        );
    }
    // And with no `params` member at all.
    let answered = server
        .handle_line(r#"{"jsonrpc":"2.0","id":4,"method":"initialize"}"#)
        .unwrap();
    let response: Value = serde_json::from_str(&answered).unwrap();
    assert_eq!(response["result"]["protocolVersion"], PROTOCOL_VERSION);
}

#[test]
fn a_notification_is_acted_on_when_it_can_be_and_is_never_answered() {
    let mut server = fresh();

    // The one the MCP handshake has the client send after `initialize`.
    assert_eq!(
        server.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
        None
    );
    // A notification nobody implements here: silently ignored.
    assert_eq!(
        server.handle_line(
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#
        ),
        None
    );
    // An explicit `id: null` is a notification too.
    assert_eq!(
        server.handle_line(r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#),
        None
    );
    // Malformed notifications are equally silent, and do nothing.
    assert_eq!(
        server.handle_line(r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"mhs_write","arguments":{"device":"mock-thermal-01"}}}"#),
        None
    );
    assert_eq!(
        server.handle_line(r#"{"jsonrpc":"2.0","method":"nope"}"#),
        None
    );
    assert_eq!(server.handle_line(r#"{"method":"tools/call"}"#), None);
    assert_eq!(
        held(&mut server, THERMAL, "bath.setpoint"),
        MhsValue::Float(22.0)
    );

    // A well-formed `tools/call` notification writes, and says nothing.
    assert_eq!(
        server.handle_line(
            r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"mhs_write","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint","value":30.0}}}"#
        ),
        None
    );
    assert_eq!(
        held(&mut server, THERMAL, "bath.setpoint"),
        MhsValue::Float(30.0)
    );

    // `id: 0` is a request, not a notification.
    let answered = server
        .handle_line(r#"{"jsonrpc":"2.0","id":0,"method":"ping"}"#)
        .unwrap();
    assert_eq!(answered, r#"{"jsonrpc":"2.0","id":0,"result":{}}"#);
}

#[test]
fn ping_answers_an_empty_object() {
    let mut server = fresh();
    assert_eq!(
        ask(&mut server, json!(1), "ping", json!({})),
        json!({ "jsonrpc": "2.0", "id": 1, "result": {} })
    );
    // `params` may be omitted.
    let answered = server
        .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#)
        .unwrap();
    assert_eq!(answered, r#"{"jsonrpc":"2.0","id":2,"result":{}}"#);
    // `_meta` (a progress token) is allowed on any request, and ignored.
    assert_eq!(
        ask(
            &mut server,
            json!(3),
            "ping",
            json!({ "_meta": { "progressToken": 9 } })
        )["result"],
        json!({})
    );
    // Anything else in `params` is not a parameter `ping` takes.
    let e = rpc_error(&ask(&mut server, json!(4), "ping", json!({ "x": 1 })));
    assert_eq!(e.code, -32602);
    assert!(e.message.contains("`ping` takes no parameters"), "{e:?}");
}

// ──────────────────────────────────────────────────────────────────────
// 2. The tool list
// ──────────────────────────────────────────────────────────────────────

/// `(tool, argument names)`. Every argument is required.
const TOOLS: [(&str, &[&str]); 10] = [
    ("mhs_discover", &[]),
    ("mhs_manifest", &["device"]),
    ("mhs_read", &["device", "channel"]),
    ("mhs_write", &["device", "channel", "value"]),
    ("mhs_run_program", &["steps"]),
    ("mhs_abort", &["device", "reason"]),
    ("mhs_grant", &["device", "channel"]),
    ("mhs_release_grant", &["device", "channel"]),
    ("mhs_preflight", &["device", "channel", "value"]),
    ("mhs_poll", &["dt"]),
];

/// The tool list of a fresh server.
fn tool_list() -> Vec<Value> {
    ask(&mut fresh(), json!(1), "tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn tools_list_is_exactly_the_ten_tools_with_strict_schemas() {
    let tools = tool_list();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    let expected: Vec<&str> = TOOLS.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, expected);
    assert_eq!(Tool::ALL.map(Tool::name), expected.as_slice());
    // The tool that must not exist, named.
    assert!(!names.contains(&"mhs_disturb"));
    assert!(Tool::from_name("mhs_disturb").is_none());
    assert!(Tool::from_name("disturb").is_none());

    for (name, tool) in names.iter().zip(tools.iter()) {
        // A tool is exactly what MCP says it is: no more, no less.
        let mut members: Vec<&str> = tool
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        members.sort_unstable();
        assert_eq!(members, ["description", "inputSchema", "name"], "{name}");
        assert_eq!(
            tool.clone(),
            serde_json::to_value(Tool::from_name(name).unwrap().definition()).unwrap()
        );
    }

    let schema_of = |name: &str| -> Value {
        tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("no tool {name}"))["inputSchema"]
            .clone()
    };
    for (name, fields) in TOOLS {
        let schema = schema_of(name);
        assert_eq!(schema["type"], "object", "{name}: {schema}");
        assert_eq!(schema["additionalProperties"], false, "{name}: {schema}");
        // A tool with no arguments advertises none.
        let mut properties: Vec<&str> = schema["properties"]
            .as_object()
            .map(|properties| properties.keys().map(String::as_str).collect())
            .unwrap_or_default();
        properties.sort_unstable();
        let mut expected: Vec<&str> = fields.to_vec();
        expected.sort_unstable();
        assert_eq!(properties, expected, "{name}: {schema}");
        let mut required: Vec<&str> = schema["required"]
            .as_array()
            .map(|r| r.iter().map(|v| v.as_str().unwrap()).collect())
            .unwrap_or_default();
        required.sort_unstable();
        assert_eq!(required, expected, "{name}: {schema}");
        // No references: a tool schema is read whole, where it sits.
        assert!(!schema.to_string().contains("$ref"), "{name}: {schema}");
    }

    // A value is any scalar, and nothing else.
    for name in ["mhs_write", "mhs_preflight"] {
        let value = &schema_of(name)["properties"]["value"];
        assert_eq!(
            value["type"],
            json!(["number", "string", "boolean", "null"]),
            "{name}: {value}"
        );
    }
    // A program is an array of steps, each the shape of a write.
    let steps = &schema_of("mhs_run_program")["properties"]["steps"];
    assert_eq!(steps["type"], "array");
    assert_eq!(steps["items"]["type"], "object");
    assert_eq!(steps["items"]["additionalProperties"], false);
    let mut step_fields: Vec<&str> = steps["items"]["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    step_fields.sort_unstable();
    assert_eq!(step_fields, ["channel", "device", "value"]);
    // `dt` is a number, or one of the three non-finite spellings.
    let dt = &schema_of("mhs_poll")["properties"]["dt"];
    assert_eq!(dt["anyOf"][0]["type"], "number");
    assert_eq!(dt["anyOf"][1]["type"], "string");
    assert_eq!(dt["anyOf"][1]["enum"], json!(["nan", "inf", "-inf"]));
}

#[test]
fn every_tool_description_states_what_it_does_and_the_safety_rule() {
    let tools = tool_list();
    let description = |name: &str| -> String {
        tools.iter().find(|t| t["name"] == name).unwrap()["description"]
            .as_str()
            .unwrap()
            .to_string()
    };
    for (name, _) in TOOLS {
        let d = description(name);
        assert!(!d.trim().is_empty(), "{name} has no description");
        // One paragraph: a tool list is read as a list.
        assert!(!d.contains('\n'), "{name}: {d:?}");
        assert!(d.ends_with('.'), "{name}: a sentence, not {d:?}");
    }
    // The rule an agent most needs, on the tool it most needs it for.
    let write = description("mhs_write");
    for needle in [
        "must not be retried blindly",
        "safety_violation",
        "grant_required",
        "aborted",
    ] {
        assert!(
            write.contains(needle),
            "mhs_write: {needle:?} missing from {write:?}"
        );
    }
    for (name, needles) in [
        (
            "mhs_run_program",
            vec!["all-or-abort", "must not be retried blindly"],
        ),
        ("mhs_abort", vec!["human operator", "reason is required"]),
        ("mhs_grant", vec!["mhs_release_grant", "destructive"]),
        ("mhs_preflight", vec!["prediction", "not a permission"]),
        ("mhs_poll", vec!["simulated", "not_monotonic"]),
    ] {
        for needle in needles {
            assert!(
                description(name).contains(needle),
                "{name}: {needle:?} missing from {:?}",
                description(name)
            );
        }
    }
}

// ──────────────────────────────────────────────────────────────────────
// 3. Tool calls
// ──────────────────────────────────────────────────────────────────────

#[test]
fn every_tool_answers_with_the_physics_of_the_device_behind_it() {
    let mut server = fresh();

    // Discover: the six devices of the mock lab.
    assert_eq!(
        tool(&mut server, "mhs_discover", json!({})),
        json!([
            ARM,
            INCUBATOR,
            LASER,
            MICROSCOPE,
            "mock-plate-handler-01",
            THERMAL
        ])
    );
    // With no `arguments` member at all.
    let answered = server
        .handle_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_discover"}}"#,
        )
        .unwrap();
    let response: Value = serde_json::from_str(&answered).unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&text(&response))
            .unwrap()
            .len(),
        6
    );

    // Manifest: the device's own, verbatim.
    let via_mcp = tool(&mut server, "mhs_manifest", json!({ "device": THERMAL }));
    let direct = server.client_mut().manifest(&id(THERMAL)).unwrap();
    let via_mcp: DeviceManifest = serde_json::from_value(via_mcp).unwrap();
    assert_eq!(via_mcp, direct);

    // Read the bath.
    assert_eq!(
        tool(
            &mut server,
            "mhs_read",
            json!({ "device": THERMAL, "channel": "bath.temperature" })
        ),
        json!({ "device": THERMAL, "channel": "bath.temperature", "value": 22.0, "t": 0.0 })
    );

    // Write 65: echoed, and the spelling is kept.
    let written = tool(
        &mut server,
        "mhs_write",
        json!({ "device": THERMAL, "channel": "bath.setpoint", "value": 65 }),
    );
    assert_eq!(
        written,
        json!({ "device": THERMAL, "channel": "bath.setpoint", "value": 65, "t": 0.0 })
    );
    assert!(text(&call(
        &mut server,
        "mhs_write",
        json!({ "device": THERMAL, "channel": "bath.setpoint", "value": 65.0 })
    ))
    .contains(r#""value":65.0,"#));

    // Write 150: the device refuses, as a tool result the agent must read.
    let e = tool_error(
        &mut server,
        "mhs_write",
        json!({ "device": THERMAL, "channel": "bath.setpoint", "value": 150.0 }),
    );
    assert_eq!(e.kind, "safety_violation");
    assert_eq!(
        e.message,
        "safety violation on mock-thermal-01:bath.setpoint: value Float(150.0) outside declared range (0.0, 100.0)"
    );
    assert_eq!(
        held(&mut server, THERMAL, "bath.setpoint"),
        MhsValue::Float(65.0),
        "a refused write changes nothing"
    );

    // A destructive channel: refused, granted, accepted, released, refused.
    let gripper = json!({ "device": ARM, "channel": "gripper.cmd" });
    let close = json!({ "device": ARM, "channel": "gripper.cmd", "value": 0.5 });
    assert_eq!(
        tool_error(&mut server, "mhs_write", close.clone()).kind,
        "grant_required"
    );
    assert_eq!(tool(&mut server, "mhs_grant", gripper.clone()), Value::Null);
    assert_eq!(
        tool(&mut server, "mhs_write", close.clone())["value"],
        json!(0.5)
    );
    assert_eq!(
        tool(&mut server, "mhs_release_grant", gripper.clone()),
        Value::Null
    );
    assert_eq!(
        tool_error(&mut server, "mhs_write", close.clone()).kind,
        "grant_required"
    );

    // Preflight: 150 would not be accepted, and the reasons say why. It
    // touches nothing: the bath is exactly as the write above left it.
    let preflight: PreflightReport = serde_json::from_value(tool(
        &mut server,
        "mhs_preflight",
        json!({ "device": THERMAL, "channel": "bath.setpoint", "value": 150 }),
    ))
    .unwrap();
    assert!(!preflight.accepted);
    assert!(!preflight.violations.is_empty());
    assert!(!preflight.requires_grant);
    assert_eq!(
        held(&mut server, THERMAL, "bath.setpoint"),
        MhsValue::Float(65.0)
    );
    // A value the envelope accepts, on a destructive channel: accepted,
    // and a grant is still needed to write it.
    let preflight: PreflightReport = serde_json::from_value(tool(
        &mut server,
        "mhs_preflight",
        json!({ "device": ARM, "channel": "gripper.cmd", "value": 0.5 }),
    ))
    .unwrap();
    assert!(preflight.accepted);
    assert!(preflight.requires_grant);

    // Abort: a receipt, then every write answers `aborted`.
    assert_eq!(
        tool(
            &mut server,
            "mhs_abort",
            json!({ "device": THERMAL, "reason": "operator: door open" })
        ),
        json!({ "device": THERMAL, "reason": "operator: door open", "latched": true })
    );
    let e = tool_error(
        &mut server,
        "mhs_write",
        json!({ "device": THERMAL, "channel": "bath.setpoint", "value": 40.0 }),
    );
    assert_eq!(e.kind, "aborted");
    assert_eq!(e.message, "device latched after abort: operator: door open");
    // A grant cannot be taken on a latched device either.
    assert_eq!(
        tool_error(
            &mut server,
            "mhs_grant",
            json!({ "device": THERMAL, "channel": "bath.setpoint" })
        )
        .kind,
        "aborted"
    );
    // Nor does a dry run pretend the latch is not there: the mock answers
    // a preflight with the write's own error, and MCP carries that as it
    // carries any device error.
    assert_eq!(
        tool_error(
            &mut server,
            "mhs_preflight",
            json!({ "device": THERMAL, "channel": "bath.setpoint", "value": 40.0 })
        )
        .kind,
        "aborted"
    );

    // Poll: time advances, and a non-finite tick is refused.
    assert_eq!(
        tool(&mut server, "mhs_poll", json!({ "dt": 0.5 })),
        json!(0.5)
    );
    assert_eq!(
        tool(
            &mut server,
            "mhs_read",
            json!({ "device": THERMAL, "channel": "bath.setpoint" })
        )["t"],
        json!(0.5)
    );
    let e = tool_error(&mut server, "mhs_poll", json!({ "dt": "nan" }));
    assert_eq!(e.kind, "not_monotonic");
    assert_eq!(e.message, "clock only advances");
    for spelling in ["inf", "-inf", "NaN", "INF", "-Inf"] {
        assert_eq!(
            tool_error(&mut server, "mhs_poll", json!({ "dt": spelling })).kind,
            "not_monotonic",
            "{spelling}"
        );
    }
    // The clock is where the refused ticks left it.
    assert_eq!(
        tool(&mut server, "mhs_poll", json!({ "dt": 1.5 })),
        json!(2.0)
    );

    // A blank reason is the device's to refuse.
    let e = tool_error(
        &mut server,
        "mhs_abort",
        json!({ "device": LASER, "reason": "   " }),
    );
    assert_eq!(e.kind, "bad_value");
}

#[test]
fn a_program_latches_the_devices_it_touched() {
    let mut server = fresh();
    let receipt: ProgramReceipt = serde_json::from_value(tool(
        &mut server,
        "mhs_run_program",
        json!({ "steps": [
            { "device": THERMAL, "channel": "pump.duty", "value": 50.0 },
            { "device": MICROSCOPE, "channel": "camera.gain", "value": 12.0 },
            { "device": THERMAL, "channel": "bath.setpoint", "value": 200.0 }
        ] }),
    ))
    .unwrap();
    assert!(!receipt.completed);
    assert_eq!(receipt.accepted_steps, 2);
    assert!(receipt
        .abort_reason
        .unwrap()
        .contains("outside declared range"));
    // Both devices the program touched are latched…
    assert_eq!(
        tool_error(
            &mut server,
            "mhs_write",
            json!({ "device": THERMAL, "channel": "pump.duty", "value": 50.0 })
        )
        .kind,
        "aborted"
    );
    assert_eq!(
        tool_error(
            &mut server,
            "mhs_write",
            json!({ "device": MICROSCOPE, "channel": "camera.gain", "value": 12.0 })
        )
        .kind,
        "aborted"
    );
    // …and a device it never reached is not.
    assert_eq!(
        tool(
            &mut server,
            "mhs_write",
            json!({ "device": LASER, "channel": "piezo.target", "value": 80.0 })
        )["value"],
        json!(80.0)
    );

    // An empty program completes, and writes nothing.
    let receipt: ProgramReceipt =
        serde_json::from_value(tool(&mut server, "mhs_run_program", json!({ "steps": [] })))
            .unwrap();
    assert!(receipt.completed);
    assert_eq!(receipt.accepted_steps, 0);
    assert_eq!(receipt.abort_reason, None);
}

#[test]
fn every_step_is_checked_before_any_step_runs() {
    let mut server = fresh();
    let response = call(
        &mut server,
        "mhs_run_program",
        json!({ "steps": [
            { "device": THERMAL, "channel": "pump.duty", "value": 50.0 },
            { "device": THERMAL, "channel": "bath.setpoint", "value": { "Float": 200.0 } }
        ] }),
    );
    let e = rpc_error(&response);
    assert_eq!(e.code, -32602);
    assert!(e.message.contains("`steps[1]`"), "{e:?}");
    assert!(e.message.contains("`value` is not a value"), "{e:?}");
    assert_eq!(
        held(&mut server, THERMAL, "pump.duty"),
        MhsValue::Float(0.0),
        "no step ran"
    );
}

#[test]
fn the_text_carries_every_member_of_a_sample() {
    // Members that all differ, so a dropped or swapped one cannot hide.
    let sample = Sample {
        device: "d".to_string(),
        channel: "c".to_string(),
        value: MhsValue::Str("v".to_string()),
        t: 1.5,
    };
    let json = SampleJson::from(&sample);
    assert_eq!(
        serde_json::to_value(&json).unwrap(),
        json!({ "device": "d", "channel": "c", "value": "v", "t": 1.5 })
    );
    assert_eq!(
        Sample::from(
            serde_json::from_value::<SampleJson>(
                json!({ "device": "d", "channel": "c", "value": "v", "t": 1.5 })
            )
            .unwrap()
        ),
        sample
    );
}

#[test]
fn an_int_stays_an_int_and_a_float_stays_a_float() {
    let mut client = McpClient::new(InMemory::new(MockMHS::new()));
    let bath = id(THERMAL);
    for (sent, expected) in [
        (MhsValue::Int(65), MhsValue::Int(65)),
        (MhsValue::Float(65.0), MhsValue::Float(65.0)),
        (MhsValue::Float(0.1 + 0.2), MhsValue::Float(0.1 + 0.2)),
        (MhsValue::Int(i64::MIN), MhsValue::Int(i64::MIN)),
    ] {
        // The mock refuses anything outside 0..100 before it stores it, so
        // the round trip is checked on the sample the write *returns*.
        let echoed = client.write(&bath, "bath.setpoint", sent.clone());
        match &echoed {
            Ok(sample) => assert_eq!(sample.value, expected, "{sent:?}"),
            // Out of range: the refusal names the value with its spelling.
            Err(MhsError::SafetyViolation(_, why)) => {
                assert!(why.contains(&format!("{expected:?}")), "{why}")
            }
            Err(e) => panic!("{e}"),
        }
    }
    // …and the two spellings that are in range read back as they went in.
    assert_eq!(
        client
            .write(&bath, "bath.setpoint", MhsValue::Int(65))
            .unwrap()
            .value,
        MhsValue::Int(65)
    );
    assert_eq!(
        client.read(&bath, "bath.setpoint").unwrap().value,
        MhsValue::Int(65)
    );
    assert_eq!(
        client
            .write(&bath, "bath.setpoint", MhsValue::Float(65.0))
            .unwrap()
            .value,
        MhsValue::Float(65.0)
    );
    assert_eq!(
        client.read(&bath, "bath.setpoint").unwrap().value,
        MhsValue::Float(65.0)
    );
}

/// The server is generic over the client behind it, so an audited client is
/// served like any other: nothing in the server knows the audit log is
/// there, and the log still sees every call — the refused ones too.
#[cfg(feature = "audit")]
#[test]
fn the_server_serves_an_audited_client_like_any_other() {
    use quilt_mhs::audit::{AuditLog, AuditOp, Outcome};

    let mut server = McpServer::new(AuditLog::new(MockMHS::new()));
    let discover = server
        .handle_line(&line(
            json!(1),
            "tools/call",
            json!({ "name": "mhs_discover", "arguments": {} }),
        ))
        .unwrap();
    let response: Value = serde_json::from_str(&discover).unwrap();
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&text(&response))
            .unwrap()
            .len(),
        6
    );

    let refused = server
        .handle_line(&line(
            json!(2),
            "tools/call",
            json!({ "name": "mhs_write", "arguments": { "device": THERMAL, "channel": "bath.setpoint", "value": 150.0 } }),
        ))
        .unwrap();
    let response: Value = serde_json::from_str(&refused).unwrap();
    assert_eq!(response["result"]["isError"], true);
    assert_eq!(
        serde_json::from_str::<ToolError>(&text_of(&response))
            .unwrap()
            .kind,
        "safety_violation"
    );

    // The log behind the server recorded both calls, and still verifies.
    let log = server.client_mut();
    assert!(log.verify().is_ok());
    let ops: Vec<&AuditOp> = log.records().iter().map(|record| &record.op).collect();
    assert!(
        matches!(ops.as_slice(), [AuditOp::Discover, AuditOp::Write { .. }]),
        "{ops:?}"
    );
    assert!(
        matches!(log.records()[1].outcome, Outcome::Err { ref kind, .. } if kind == "safety_violation")
    );
}

// ──────────────────────────────────────────────────────────────────────
// 4. Differential conformance
// ──────────────────────────────────────────────────────────────────────

#[test]
fn conformance_over_mcp_is_identical_to_direct() {
    let direct = run_conformance(&mut MockMHS::new());

    let mut client = McpClient::new(InMemory::new(MockMHS::new()));
    // A harness shakes hands before it calls a tool.
    let hello = client.initialize(PROTOCOL_VERSION).unwrap();
    assert_eq!(hello["serverInfo"]["name"], "quilt-mhs");
    assert_eq!(client.list_tools().unwrap().len(), 10);
    let over_mcp = run_conformance(&mut client);

    assert!(all_pass(&over_mcp), "{}", report(&over_mcp));
    // Every check, every detail string — the floats, the error texts, the
    // receipt reasons, the timestamps — exactly as against the mock.
    assert_eq!(over_mcp, direct, "{}", report(&over_mcp));
    assert_eq!(report(&over_mcp), report(&direct));
}

// ──────────────────────────────────────────────────────────────────────
// 5. Errors
// ──────────────────────────────────────────────────────────────────────

#[test]
fn the_json_rpc_errors_are_the_documented_codes() {
    let mut server = fresh();

    // Not JSON: -32700, and there was no id to echo.
    let answered = server.handle_line("not json").unwrap();
    let response: Value = serde_json::from_str(&answered).unwrap();
    assert_eq!(response["id"], Value::Null);
    let e = rpc_error(&response);
    assert_eq!(e.code, -32700);
    assert!(e.message.contains("not JSON"), "{e:?}");

    // Missing `method`, and missing `jsonrpc`: -32600.
    for request in [r#"{"jsonrpc":"2.0","id":1}"#, r#"{"id":2,"method":"ping"}"#] {
        let answered = server.handle_line(request).unwrap();
        let response: Value = serde_json::from_str(&answered).unwrap();
        assert_eq!(rpc_error(&response).code, -32600, "{request}");
    }

    // Unknown method: -32601.
    let e = rpc_error(&ask(&mut server, json!(3), "nope", json!({})));
    assert_eq!(e.code, -32601);
    assert!(e.message.contains("`nope`"), "{e:?}");

    // Unknown tool, and arguments of the wrong shape: -32602.
    let e = rpc_error(&call(&mut server, "mhs_nothing", json!({})));
    assert_eq!(e.code, -32602);
    assert!(e.message.contains("unknown tool `mhs_nothing`"), "{e:?}");
    let e = rpc_error(&ask(
        &mut server,
        json!(4),
        "tools/call",
        json!({ "name": "mhs_discover", "arguments": [] }),
    ));
    assert_eq!(e.code, -32602);
    assert!(
        e.message
            .contains("`params.arguments` must be an object, not an array"),
        "{e:?}"
    );

    // A string id is echoed; so are a negative and a fractional one.
    assert_eq!(
        ask(&mut server, json!("abc"), "ping", json!({}))["id"],
        "abc"
    );
    assert_eq!(ask(&mut server, json!(-1), "ping", json!({}))["id"], -1);
    assert_eq!(ask(&mut server, json!(1.5), "ping", json!({}))["id"], 1.5);

    // A `tools/call` notification: no output, and the call is acted on.
    assert_eq!(
        server.handle_line(r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"mhs_discover","arguments":{}}}"#),
        None
    );
    assert_eq!(
        server.handle_line(r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"mhs_write","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint","value":31.0}}}"#),
        None
    );
    assert_eq!(
        held(&mut server, THERMAL, "bath.setpoint"),
        MhsValue::Float(31.0)
    );
}

#[test]
fn a_bad_id_is_an_invalid_request_answered_with_a_null_id() {
    let mut server = fresh();
    // JSON-RPC allows a string or a number; nothing else can be echoed.
    for bad in [json!(true), json!(false), json!([]), json!({ "id": 1 })] {
        let answered = server
            .handle_line(&line(bad.clone(), "ping", json!({})))
            .unwrap();
        let response: Value = serde_json::from_str(&answered).unwrap();
        assert_eq!(response["id"], Value::Null, "{bad}");
        assert_eq!(rpc_error(&response).code, -32600, "{bad}");
    }
    // An empty string is a perfectly good id.
    assert_eq!(ask(&mut server, json!(""), "ping", json!({}))["id"], "");
}

// ──────────────────────────────────────────────────────────────────────
// 5b. Error round trip
// ──────────────────────────────────────────────────────────────────────

fn same<T: PartialEq + std::fmt::Debug>(what: &str, mcp: MhsResult<T>, direct: MhsResult<T>) {
    assert_eq!(
        mcp, direct,
        "{what}: MCP must answer exactly what the direct call answers"
    );
}

#[test]
fn every_device_error_round_trips_with_its_payloads() {
    let mut client = McpClient::new(InMemory::new(MockMHS::new()));
    let mut direct = MockMHS::new();

    // Unknown — the payload is the bare device id for a missing device,
    // and `device:channel` for a missing channel.
    let mcp = client.write(&id("mock-arm-99"), "joint1.target", MhsValue::Float(5.0));
    assert!(matches!(&mcp, Err(MhsError::Unknown(_))), "{mcp:?}");
    same(
        "write to a device that does not exist",
        mcp,
        direct.write(&id("mock-arm-99"), "joint1.target", MhsValue::Float(5.0)),
    );
    let mcp = client.read(&id(THERMAL), "no.such.channel");
    assert!(matches!(&mcp, Err(MhsError::Unknown(_))), "{mcp:?}");
    same(
        "read of a channel that does not exist",
        mcp,
        direct.read(&id(THERMAL), "no.such.channel"),
    );

    // SafetyViolation — both payload strings: which channel, which limit.
    let mcp = client.write(&id(THERMAL), "bath.setpoint", MhsValue::Float(250.0));
    assert!(
        matches!(&mcp, Err(MhsError::SafetyViolation(..))),
        "{mcp:?}"
    );
    same(
        "out-of-range write",
        mcp,
        direct.write(&id(THERMAL), "bath.setpoint", MhsValue::Float(250.0)),
    );

    // GrantRequired — a destructive channel with no grant held.
    let mcp = client.write(&id(ARM), "gripper.cmd", MhsValue::Float(1.0));
    assert!(matches!(&mcp, Err(MhsError::GrantRequired(_))), "{mcp:?}");
    same(
        "destructive write without a grant",
        mcp,
        direct.write(&id(ARM), "gripper.cmd", MhsValue::Float(1.0)),
    );

    // BadValue — a string where a number belongs, on a device that is
    // not latched (the latch is checked before the value).
    let mcp = client.write(&id(MICROSCOPE), "camera.gain", MhsValue::Str("hot".into()));
    assert!(matches!(&mcp, Err(MhsError::BadValue(_))), "{mcp:?}");
    same(
        "string written to a numeric channel",
        mcp,
        direct.write(&id(MICROSCOPE), "camera.gain", MhsValue::Str("hot".into())),
    );

    // Aborted — the latch carries the operator's reason verbatim.
    same(
        "abort",
        client.abort(&id(INCUBATOR), "mcp: estop"),
        direct.abort(&id(INCUBATOR), "mcp: estop"),
    );
    let mcp = client.write(&id(INCUBATOR), "chamber.setpoint", MhsValue::Float(37.0));
    assert!(
        matches!(&mcp, Err(MhsError::Aborted(r)) if r == "mcp: estop"),
        "{mcp:?}"
    );
    same(
        "write after abort",
        mcp,
        direct.write(&id(INCUBATOR), "chamber.setpoint", MhsValue::Float(37.0)),
    );

    // NotMonotonic — no payload, and the tick never reaches the clock.
    for dt in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0] {
        let mcp = client.poll(dt);
        assert_eq!(mcp, Err(MhsError::NotMonotonic), "poll({dt})");
        same("non-finite or non-positive tick", mcp, direct.poll(dt));
    }
    // The clock is where the refused ticks left it.
    same(
        "clock after refused ticks",
        client.poll(1.0),
        direct.poll(1.0),
    );

    // Transport — a transport that cannot step time says so through MCP,
    // unchanged: the server serves any client, not only the mock.
    let mut nopoll = McpClient::new(InMemory::new(NoPoll(MockMHS::new())));
    assert_eq!(
        nopoll.poll(1.0),
        Err(MhsError::Transport(
            "poll unsupported on this transport".into()
        ))
    );
    // Everything else about that server is the mock's.
    assert_eq!(
        nopoll.read(&id(THERMAL), "bath.temperature").unwrap().value,
        MhsValue::Float(22.0)
    );
}

#[test]
fn every_error_kind_has_its_own_spelling_and_is_rebuilt_from_it() {
    let cases = [
        (MhsError::Unknown("mock-x:nope".into()), "unknown"),
        (
            MhsError::SafetyViolation(
                "mock-thermal-01:bath.setpoint".into(),
                "value Float(250.0) outside declared range (0.0, 100.0)".into(),
            ),
            "safety_violation",
        ),
        (
            MhsError::GrantRequired("mock-arm-01:gripper.cmd is destructive".into()),
            "grant_required",
        ),
        (MhsError::Aborted("operator: door open".into()), "aborted"),
        (
            MhsError::BadValue("mock-x:joint: NaN and infinities are never values".into()),
            "bad_value",
        ),
        (MhsError::NotMonotonic, "not_monotonic"),
        (
            MhsError::Transport("poll unsupported on this transport".into()),
            "transport",
        ),
    ];
    for (error, kind) in &cases {
        let tool_error = ToolError::from_error(error);
        assert_eq!(tool_error.kind, *kind, "{error}");
        assert_eq!(tool_error.message, error.to_string(), "{error}");
        // The JSON an agent reads, and the error a Rust client rebuilds.
        let text = tool_error.text();
        assert_eq!(
            text,
            format!(
                r#"{{"kind":"{kind}","message":{}}}"#,
                serde_json::to_string(&error.to_string()).unwrap()
            )
        );
        assert_eq!(
            serde_json::from_str::<ToolError>(&text)
                .unwrap()
                .to_mhs_error(),
            *error,
            "{error}"
        );
    }
    // A message outside the grammar, or a kind this crate does not know, is
    // a transport error carrying the message unchanged.
    for (kind, message) in [
        ("safety_violation", "no separator here"),
        ("quantum", "safety violation on a:b: why"),
        ("unknown", "a message with no prefix"),
        ("", ""),
    ] {
        let error = ToolError {
            kind: kind.into(),
            message: message.into(),
        };
        assert_eq!(
            error.to_mhs_error(),
            MhsError::Transport(message.into()),
            "{kind}"
        );
    }
}

#[test]
fn the_client_refuses_what_json_cannot_spell_before_sending_it() {
    let mut client = McpClient::new(InMemory::new(MockMHS::new()));
    let bath = id(THERMAL);
    let before = {
        let lab = client.transport_mut().server.client_mut();
        (lab.write_count(), lab.read_count(), lab.clock)
    };

    let e = client
        .write(&bath, "bath.setpoint", MhsValue::Float(f64::NAN))
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::BadValue(m) if m.contains("MCP cannot carry them")),
        "{e:?}"
    );
    // A program with one unsendable step reaches no device at all.
    let steps = vec![
        Command {
            device: bath.clone(),
            channel: "bath.setpoint".into(),
            value: MhsValue::Float(40.0),
        },
        Command {
            device: bath.clone(),
            channel: "bath.setpoint".into(),
            value: MhsValue::Float(f64::INFINITY),
        },
    ];
    let e = client.run_program(steps).unwrap_err();
    assert!(
        matches!(&e, MhsError::BadValue(m) if m.contains("MCP cannot carry them")),
        "{e:?}"
    );
    let e = client
        .preflight(&bath, "bath.setpoint", MhsValue::Float(f64::NAN))
        .unwrap_err();
    assert!(matches!(&e, MhsError::BadValue(_)), "{e:?}");

    let lab = client.transport_mut().server.client_mut();
    assert_eq!(
        (lab.write_count(), lab.read_count(), lab.clock),
        before,
        "nothing reached the device"
    );
    assert!(
        lab.journal.is_empty(),
        "nothing reached the device: {:?}",
        lab.journal
    );

    // `poll` is the exception: a non-finite tick is sent, in its spelling,
    // so that the device can refuse it.
    assert_eq!(client.poll(f64::NAN), Err(MhsError::NotMonotonic));
    assert_eq!(client.poll(f64::INFINITY), Err(MhsError::NotMonotonic));
    assert_eq!(client.poll(f64::NEG_INFINITY), Err(MhsError::NotMonotonic));
    assert_eq!(client.poll(0.25), Ok(0.25));
    // One tick reached the device: the only entry in its journal.
    let lab = client.transport_mut().server.client_mut();
    assert_eq!(lab.journal.len(), 1, "{:?}", lab.journal);
    assert_eq!(lab.clock, 0.25);
}

// ──────────────────────────────────────────────────────────────────────
// 6. Robustness
// ──────────────────────────────────────────────────────────────────────

/// What a server did with one line.
#[derive(Debug, PartialEq)]
enum Seen {
    /// Nothing came back: a blank line or a notification.
    Nothing,
    /// A successful response with this id.
    Ok(Value),
    /// A JSON-RPC error with this id and code.
    Rpc(Value, i64),
    /// A tool result with `isError: true`, with this id and error kind.
    Tool(Value, String),
}

/// Handle one line and classify the answer: what came back, the message
/// (or the tool result's text) for substring checks, and the raw line.
fn observe(server: &mut McpServer<MockMHS>, line: &str) -> (Seen, String, Option<String>) {
    let Some(answered) = server.handle_line(line) else {
        return (Seen::Nothing, String::new(), None);
    };
    let response: Value = serde_json::from_str(&answered)
        .unwrap_or_else(|e| panic!("response is not JSON ({e}): {answered}"));
    let id = response["id"].clone();
    if let Some(error) = response.get("error") {
        let message = error["message"].as_str().unwrap().to_string();
        return (
            Seen::Rpc(id, error["code"].as_i64().unwrap()),
            message,
            Some(answered),
        );
    }
    let result = &response["result"];
    match result.get("content") {
        Some(_) => {
            let text = text_of(&response);
            if result["isError"] == true {
                let kind = serde_json::from_str::<ToolError>(&text).unwrap().kind;
                (Seen::Tool(id, kind), text, Some(answered))
            } else {
                (Seen::Ok(id), text, Some(answered))
            }
        }
        None => (Seen::Ok(id), String::new(), Some(answered)),
    }
}

fn ok(id: i64) -> Seen {
    Seen::Ok(json!(id))
}

fn rpc(id: Option<i64>, code: i64) -> Seen {
    Seen::Rpc(id.map(|id| json!(id)).unwrap_or(Value::Null), code)
}

fn tool_failed(id: i64, kind: &str) -> Seen {
    Seen::Tool(json!(id), kind.to_string())
}

#[test]
fn the_server_answers_garbage_with_a_json_rpc_error_and_never_panics() {
    let mib = "x".repeat(1 << 20);
    let deep_arrays = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
    let deep_objects = format!("{}0{}", r#"{"a":"#.repeat(10_000), "}".repeat(10_000));
    let thermal = r#""device":"mock-thermal-01","channel":"bath.setpoint""#;
    let write = |value: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"mhs_write","arguments":{{{thermal},"value":{value}}}}}}}"#
        )
    };
    let read = r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":"mock-thermal-01","channel":"bath.temperature"}}}"#;

    // (line, what comes back, substrings the message must carry)
    let cases: Vec<(String, Seen, Vec<&str>)> = vec![
        // Blank lines produce nothing.
        ("".into(), Seen::Nothing, vec![]),
        ("   ".into(), Seen::Nothing, vec![]),
        ("\t \r\n".into(), Seen::Nothing, vec![]),
        // Not JSON at all.
        ("not json".into(), rpc(None, -32700), vec!["not JSON"]),
        ("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"} trailing".into(), rpc(None, -32700), vec![]),
        // Two objects on one line: neither is acted on.
        ("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"} {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}".into(), rpc(None, -32700), vec![]),
        // JSON, but not an object.
        ("[1,2]".into(), rpc(None, -32600), vec!["not an array"]),
        ("null".into(), rpc(None, -32600), vec!["not null"]),
        ("5".into(), rpc(None, -32600), vec!["not a number"]),
        ("true".into(), rpc(None, -32600), vec!["not a boolean"]),
        ("\"text\"".into(), rpc(None, -32600), vec!["not a string"]),
        // An object, but not a request.
        // An empty object has no id: a notification, and so silent.
        ("{}".into(), Seen::Nothing, vec![]),
        (r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#.into(), rpc(Some(1), -32600), vec!["`jsonrpc`"]),
        (r#"{"jsonrpc":2.0,"id":1,"method":"ping"}"#.into(), rpc(Some(1), -32600), vec!["`jsonrpc`"]),
        (r#"{"jsonrpc":"2.0","id":1}"#.into(), rpc(Some(1), -32600), vec!["no `method`"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":5}"#.into(), rpc(Some(1), -32600), vec!["`method` must be a string"]),
        // An id that cannot be echoed gets `null`; one that can is echoed.
        (r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#.into(), rpc(None, -32600), vec!["`id`"]),
        (r#"{"jsonrpc":"2.0","id":[1],"method":"ping"}"#.into(), rpc(None, -32600), vec!["`id`"]),
        (r#"{"jsonrpc":"2.0","id":{"a":1},"method":"ping"}"#.into(), rpc(None, -32600), vec!["`id`"]),
        (r#"{"jsonrpc":"2.0","id":18446744073709551615,"method":"ping"}"#.into(), Seen::Ok(json!(u64::MAX)), vec![]),
        // An unknown method.
        (r#"{"jsonrpc":"2.0","method":"nope","id":1}"#.into(), rpc(Some(1), -32601), vec!["`nope`"]),
        // Params: wrong shape, unexpected member, wrong type.
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":"x"}"#.into(), rpc(Some(1), -32602), vec!["`params` must be an object, not a string"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":[]}"#.into(), rpc(Some(1), -32602), vec!["`params` must be an object, not an array"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{}}"#.into(), rpc(Some(1), -32602), vec!["no `name`"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":5}}"#.into(), rpc(Some(1), -32602), vec!["`params.name` must be a string"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_discover","arguments":{},"extra":1}}"#.into(), rpc(Some(1), -32602), vec!["unexpected member `extra`"]),
        // A member outside `params` is none of the server's business.
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_discover","arguments":{}},"x":1}"#.into(), ok(1), vec![]),
        // Arguments: missing, extra, wrongly typed, not a value.
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":"x"}}}"#.into(), rpc(Some(1), -32602), vec!["missing field `channel`"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":5,"channel":"y"}}}"#.into(), rpc(Some(1), -32602), vec!["`device` must be a string, not a number"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":"x","channel":"y","extra":true}}}"#.into(), rpc(Some(1), -32602), vec!["unknown field `extra`"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_discover","arguments":{"x":1}}}"#.into(), rpc(Some(1), -32602), vec!["unknown field `x`"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_discover","arguments":null}}"#.into(), rpc(Some(1), -32602), vec!["must be an object, not null"]),
        (write("[1]"), rpc(Some(7), -32602), vec!["`value` is not a value"]),
        (write(r#"{"Float":1}"#), rpc(Some(7), -32602), vec!["`value` is not a value"]),
        (write("[[1]]"), rpc(Some(7), -32602), vec!["`value` is not a value"]),
        // Steps are checked one by one before anything runs.
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_run_program","arguments":{"steps":{}}}}"#.into(), rpc(Some(1), -32602), vec!["an array of steps"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_run_program","arguments":{"steps":[5]}}}"#.into(), rpc(Some(1), -32602), vec!["`steps[0]` must be an object, not a number"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_run_program","arguments":{"steps":[[1]]}}}"#.into(), rpc(Some(1), -32602), vec!["`steps[0]` must be an object, not an array"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_run_program","arguments":{"steps":[{"device":"x","channel":"y","value":1},{"device":"x","channel":"y","value":1,"extra":true}]}}}"#.into(), rpc(Some(1), -32602), vec!["`steps[1]`", "unknown field `extra`"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_run_program","arguments":{"steps":[{"device":"x","channel":"y","value":1},{},{}]}}}"#.into(), rpc(Some(1), -32602), vec!["`steps[1]`", "missing field `device`"]),
        (r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_run_program","arguments":{"steps":[{"device":"x","channel":"y","value":{"a":{"b":[1,2,{}]}}}]}}}"#.into(), rpc(Some(1), -32602), vec!["`steps[0]`", "`value` is not a value"]),
        // The device's own refusals are tool results, not JSON-RPC errors.
        (r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"mhs_abort","arguments":{"device":"mock-thermal-01","reason":"   "}}}"#.into(), tool_failed(7, "bad_value"), vec![]),
        (r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":"mock-thermal-01","channel":"nope"}}}"#.into(), tool_failed(7, "unknown"), vec![]),
        (r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint","value":1}}}"#.into(), rpc(Some(7), -32602), vec!["unknown field `value`"]),
        // Notifications: acted on, never answered — well-formed or not.
        (r#"{"jsonrpc":"2.0","id":null,"method":"tools/call","params":{"name":"mhs_discover","arguments":{}}}"#.into(), Seen::Nothing, vec![]),
        (r#"{"jsonrpc":"2.0","method":"ping"}"#.into(), Seen::Nothing, vec![]),
        (r#"{"jsonrpc":"2.0","method":"nope"}"#.into(), Seen::Nothing, vec![]),
        (r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"mhs_write","arguments":{"device":"x"}}}"#.into(), Seen::Nothing, vec![]),
        (r#"{"jsonrpc":"2.0","id":null,"method":"tools/call","params":{"name":"mhs_poll","arguments":{"dt":"5"}}}"#.into(), Seen::Nothing, vec![]),
        // The non-finite spellings: the three, in any case; nothing else.
        (r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mhs_poll","arguments":{"dt":"NaN"}}}"#.into(), tool_failed(9, "not_monotonic"), vec![]),
        (r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mhs_poll","arguments":{"dt":"-INF"}}}"#.into(), tool_failed(9, "not_monotonic"), vec![]),
        (r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mhs_poll","arguments":{"dt":"infinity"}}}"#.into(), rpc(Some(9), -32602), vec!["`dt` must be a number"]),
        (r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mhs_poll","arguments":{"dt":"5"}}}"#.into(), rpc(Some(9), -32602), vec!["`dt` must be a number"]),
        (r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mhs_poll","arguments":{"dt":null}}}"#.into(), rpc(Some(9), -32602), vec!["`dt` must be a number, not null"]),
        (r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mhs_poll","arguments":{"dt":{}}}}"#.into(), rpc(Some(9), -32602), vec!["`dt` must be a number, not an object"]),
        (r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mhs_poll","arguments":{"dt":1e400}}}"#.into(), rpc(None, -32700), vec!["out of range"]),
        // A 1 MiB line: as garbage, as an argument the tool does not take,
        // as a value the device refuses for its own reasons, as a device
        // that does not exist.
        (mib.clone(), rpc(None, -32700), vec!["not JSON"]),
        (
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"mhs_discover","arguments":{"pad":"PAD"}}}"#.replace("PAD", &mib),
            rpc(Some(7), -32602),
            vec!["unknown field `pad`"],
        ),
        (write(&format!(r#""{mib}""#)), tool_failed(7, "bad_value"), vec![]),
        (r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":""#.to_string() + &mib + r#"","channel":"bath.temperature"}}}"#, tool_failed(8, "unknown"), vec![]),
        (format!(r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"mhs_run_program","arguments":{{"steps":[{{"device":"mock-thermal-01","channel":"pump.duty","value":50}}]}},"pad":"{mib}"}}}}"#), rpc(Some(7), -32602), vec!["unexpected member `pad`"]),
        // U+FFFD replacement characters, wherever they land.
        ("\u{FFFD}".into(), rpc(None, -32700), vec!["not JSON"]),
        (format!("\u{FFFD}{mib}"), rpc(None, -32700), vec!["not JSON"]),
        // …and inside a JSON string, where it is a perfectly good
        // character: the device simply does not exist.
        (r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":"__FFFD__","channel":"y"}}}"#.replace("__FFFD__", "\u{FFFD}"), tool_failed(7, "unknown"), vec![]),
        // Deep nesting: past serde_json's recursion limit is a parse
        // error, not a crash; under it, the line is simply wrong.
        (deep_arrays, rpc(None, -32700), vec!["recursion limit"]),
        (deep_objects, rpc(None, -32700), vec!["recursion limit"]),
        (format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"mhs_discover","arguments":{{"deep":{}}}}}}}"#, "[".repeat(100) + &"]".repeat(100)), rpc(Some(1), -32602), vec!["unknown field `deep`"]),
        // A raw control character inside a JSON string is not JSON.
        ("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\",\"params\":{\"a\":\"\u{1}\"}}".into(), rpc(None, -32700), vec!["not JSON"]),
        // Numbers at the edges: a huge integer is a float the device
        // refuses on its range; the integer bounds are integers.
        (write("123456789012345678901234567890"), tool_failed(7, "safety_violation"), vec![]),
        (write("-9223372036854775808"), tool_failed(7, "safety_violation"), vec![]),
        (write("9223372036854775807"), tool_failed(7, "safety_violation"), vec![]),
        // A fault-injection tool does not exist, by any spelling.
        (r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"mhs_disturb","arguments":{"device":"mock-laser-01","channel":"lock.state","value":2}}}"#.into(), rpc(Some(7), -32602), vec!["unknown tool `mhs_disturb`"]),
        (r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"disturb","arguments":{}}}"#.into(), rpc(Some(7), -32602), vec!["unknown tool `disturb`"]),
        (r#"{"jsonrpc":"2.0","id":7,"method":"disturb","params":{}}"#.into(), rpc(Some(7), -32601), vec!["unknown method `disturb`"]),
        // And, for contrast, requests that are simply right.
        (read.to_string(), ok(8), vec![]),
        (r#"{"jsonrpc":"2.0","id":0,"method":"ping"}"#.into(), ok(0), vec![]),
    ];

    let mut server = fresh();
    for (line, expected, substrings) in &cases {
        let (seen, message, answered) = observe(&mut server, line);
        assert_eq!(
            seen, *expected,
            "line {line:.120}:\n  saw      {seen:?}\n  expected {expected:?}\n  message  {message}"
        );
        for needle in substrings {
            assert!(
                message.contains(needle),
                "line {line:.120}: message {message} does not mention {needle:?}"
            );
        }
        // Every response, whatever it answered, is one line of JSON-RPC.
        if let Some(answered) = answered {
            assert!(
                !answered.contains('\n'),
                "line {line:.120}: a response is one line"
            );
            let parsed: Value =
                serde_json::from_str(&answered).unwrap_or_else(|e| panic!("{e}: {answered}"));
            assert_eq!(parsed["jsonrpc"], "2.0");
        }
        // The device never moved on a malformed request.
        assert_eq!(
            held(&mut server, THERMAL, "bath.setpoint"),
            MhsValue::Float(22.0),
            "line {line:.120} changed the device"
        );
    }
    assert!(cases.len() >= 60, "{} abusive lines", cases.len());
}

// ──────────────────────────────────────────────────────────────────────
// 7. Over a real pipe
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

fn hang_up(pipe: &Pipe) {
    // A panic elsewhere in the test must not keep the other end waiting
    // forever: the flag is all that matters, so take the guard regardless.
    let mut flow = pipe.flow.lock().unwrap_or_else(PoisonError::into_inner);
    flow.hung_up = true;
    pipe.changed.notify_all();
}

/// The write end of a pipe.
struct PipeWriter(Arc<Pipe>);

/// The read end of a pipe. `read` blocks until bytes arrive or the writer
/// hangs up — what a socket does — so the server sees real blocking reads.
struct PipeReader(Arc<Pipe>);

fn pipe() -> (PipeWriter, PipeReader) {
    let pipe = Arc::new(Pipe::default());
    (PipeWriter(Arc::clone(&pipe)), PipeReader(pipe))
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

/// One end of an in-memory duplex stream: reads what the other end writes.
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

/// A server over a fresh mock lab, serving on its own thread.
fn spawn_server() -> (Duplex, thread::JoinHandle<io::Result<()>>) {
    let (mine, theirs) = Duplex::pair();
    let Duplex { rx, tx } = theirs;
    let server =
        thread::spawn(move || McpServer::new(MockMHS::new()).serve(BufReader::new(rx), tx));
    (mine, server)
}

/// Write one request line and read exactly one response line.
fn exchange(reader: &mut BufReader<PipeReader>, writer: &mut PipeWriter, request: &str) -> String {
    writer.write_all(request.as_bytes()).unwrap();
    writer.write_all(b"\n").unwrap();
    writer.flush().unwrap();
    let mut response = String::new();
    let read = reader.read_line(&mut response).unwrap();
    assert!(read > 0, "the server hung up before answering {request}");
    response
}

#[test]
fn a_served_server_writes_nothing_to_its_output_but_json_rpc_lines() {
    let (mine, server) = spawn_server();
    let Duplex { rx, tx: mut writer } = mine;
    let mut reader = BufReader::new(rx);

    let requests = [
        line(json!(1), "initialize", json!({ "protocolVersion": "2025-06-18" })),
        line(json!(2), "tools/list", json!({})),
        line(
            json!(3),
            "tools/call",
            json!({ "name": "mhs_read", "arguments": { "device": THERMAL, "channel": "bath.temperature" } }),
        ),
        // One the device refuses: still a response line, still JSON-RPC.
        line(
            json!(4),
            "tools/call",
            json!({ "name": "mhs_write", "arguments": { "device": THERMAL, "channel": "bath.setpoint", "value": 150.0 } }),
        ),
        // One that is malformed: an error line.
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"mhs_read","arguments":[]}}"#.to_string(),
    ];
    for (i, request) in requests.iter().enumerate() {
        let response = exchange(&mut reader, &mut writer, request);
        // Exactly one line, ending in exactly one newline.
        assert!(
            response.ends_with('\n') && !response[..response.len() - 1].contains('\n'),
            "{response:?}"
        );
        let parsed: Value = serde_json::from_str(response.trim())
            .unwrap_or_else(|e| panic!("stdout is not JSON-RPC ({e}): {response:?}"));
        assert_eq!(parsed["jsonrpc"], "2.0", "{parsed}");
        assert_eq!(parsed["id"], json!(i as i64 + 1), "{parsed}");
        match i + 1 {
            1 => assert_eq!(parsed["result"]["serverInfo"]["name"], "quilt-mhs"),
            2 => assert_eq!(parsed["result"]["tools"].as_array().unwrap().len(), 10),
            3 => assert_eq!(parsed["result"]["content"][0]["text"], "{\"device\":\"mock-thermal-01\",\"channel\":\"bath.temperature\",\"value\":22.0,\"t\":0.0}"),
            4 => assert_eq!(parsed["result"]["isError"], true),
            5 => assert_eq!(parsed["error"]["code"], -32602),
            _ => unreachable!(),
        }
    }

    // Hanging up ends the server's input; it then ends its output, and
    // everything it ever wrote is what was read above — not a byte more.
    drop(writer);
    server
        .join()
        .expect("the server thread panicked")
        .expect("serve ended on an io error");
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).unwrap();
    assert!(
        rest.is_empty(),
        "the server wrote {rest:?} beyond its responses"
    );
}

#[test]
fn conformance_over_a_stdio_pipe_is_identical_to_direct() {
    let (mine, server) = spawn_server();
    let mut client = McpClient::new(StdioTransport::new(BufReader::new(mine.rx), mine.tx));
    client.initialize(PROTOCOL_VERSION).unwrap();
    let over_pipe = run_conformance(&mut client);
    drop(client);
    server
        .join()
        .expect("the server thread panicked")
        .expect("serve ended on an io error");

    assert!(all_pass(&over_pipe), "{}", report(&over_pipe));
    assert_eq!(
        report(&over_pipe),
        report(&run_conformance(&mut MockMHS::new()))
    );
}

// ──────────────────────────────────────────────────────────────────────
// 8. Fault injection
// ──────────────────────────────────────────────────────────────────────

#[test]
fn disturb_is_not_exposed_over_mcp() {
    let mut client = McpClient::new(InMemory::new(MockMHS::new()));
    // The client refuses before anything is sent: there is no tool to call.
    let e = client
        .disturb(&id(LASER), "lock.state", MhsValue::Float(2.0))
        .unwrap_err();
    assert_eq!(e, MhsError::Transport(DISTURB_NOT_EXPOSED.into()));
    assert!(e.to_string().contains("fault injection"), "{e}");
    let lab = client.transport_mut().server.client_mut();
    assert!(
        lab.journal.is_empty(),
        "nothing reached the device: {:?}",
        lab.journal
    );
    assert_eq!(
        lab.read(&id(LASER), "lock.state").unwrap().value,
        MhsValue::Float(0.0)
    );

    // And the server has no such tool, by any spelling or any path.
    let mut server = fresh();
    for name in [
        "mhs_disturb",
        "disturb",
        "mhs_inject_fault",
        "mhs_set_state",
    ] {
        let e = rpc_error(&call(
            &mut server,
            name,
            json!({ "device": LASER, "channel": "lock.state", "value": 2 }),
        ));
        assert_eq!(e.code, -32602, "{name}");
        assert!(
            e.message.starts_with(&format!("unknown tool `{name}`")),
            "{e:?}"
        );
    }
    assert_eq!(
        rpc_error(&ask(
            &mut server,
            json!(1),
            "disturb",
            json!({ "device": LASER, "channel": "lock.state", "value": 2 })
        ))
        .code,
        -32601
    );
    // Not through a notification either: silent, and nothing reaches the
    // device.
    assert_eq!(
        server.handle_line(r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"mhs_disturb","arguments":{"device":"mock-laser-01","channel":"lock.state","value":2}}}"#),
        None
    );
    assert_eq!(held(&mut server, LASER, "lock.state"), MhsValue::Float(0.0));
    // `client_mut` is the operator's door, not the agent's: the test — which
    // stands in for an operator — reaches the client the server serves.
    server
        .client_mut()
        .disturb(&id(LASER), "lock.state", MhsValue::Float(2.0))
        .unwrap();
    assert_eq!(
        tool(
            &mut server,
            "mhs_read",
            json!({ "device": LASER, "channel": "lock.state" })
        )["value"],
        json!(2.0),
        "and the agent reads what physics did"
    );
}

// ──────────────────────────────────────────────────────────────────────
// 9. `serve`: the loop itself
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
    input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\r\n");
    input.extend_from_slice(b"   \n");
    input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"method\":\"tools/call\",\"params\":{\"name\":\"mhs_discover\",\"arguments\":{}}}\n");
    input.extend_from_slice(b"\xff\xfe\n");
    input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}"); // no newline, then EOF
    let mut output = Vec::new();
    fresh().serve(Cursor::new(input), &mut output).unwrap();
    let lines = responses(&output);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[0]["result"], json!({}));
    assert_eq!(lines[1]["id"], Value::Null);
    assert_eq!(lines[1]["error"]["code"], -32700);
    assert!(lines[1]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("UTF-8"));
    assert_eq!(lines[2]["id"], 2);
    assert_eq!(lines[2]["result"], json!({}));
}

#[test]
fn serve_refuses_a_line_longer_than_the_limit_and_keeps_serving() {
    let mut input = Vec::new();
    // Well past the limit, so the discarded tail itself spans many
    // discard chunks.
    let too_long = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_discover","arguments":{"pad":"PAD"}}}}"#
        .replace("PAD", &"x".repeat(MAX_LINE_BYTES + 100_000));
    assert!(too_long.len() > MAX_LINE_BYTES);
    input.extend_from_slice(too_long.as_bytes());
    input.extend_from_slice(b"\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n");
    let mut output = Vec::new();
    fresh().serve(Cursor::new(input), &mut output).unwrap();
    let lines = responses(&output);
    assert_eq!(lines.len(), 2, "{lines:?}");
    // The line was never parsed, so there is no id to echo.
    assert_eq!(lines[0]["id"], Value::Null);
    assert_eq!(lines[0]["error"]["code"], -32600);
    assert!(lines[0]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("longer than"));
    assert_eq!(lines[1]["id"], 2);
    assert_eq!(lines[1]["result"], json!({}));
}

// ──────────────────────────────────────────────────────────────────────
// 10. A client on a dead or lying connection
// ──────────────────────────────────────────────────────────────────────

/// What a connection answered, pre-recorded, so the client can be pointed
/// at a server that misbehaves.
fn answered_by(script: &[u8]) -> MhsResult<Value> {
    McpClient::new(StdioTransport::new(
        BufReader::new(Cursor::new(script.to_vec())),
        io::sink(),
    ))
    .call(Tool::Discover, json!({}))
}

#[test]
fn a_client_whose_connection_closes_or_lies_reports_a_transport_fault() {
    // Closed before any byte.
    let e = answered_by(b"").unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(m) if m.contains("connection closed")),
        "{e:?}"
    );
    // Not JSON, not an object, not JSON-RPC 2.0.
    for (script, needle) in [
        (&b"not json\n"[..], "is not JSON"),
        (b"[1]\n", "not a JSON object"),
        (b"{\"id\":1,\"result\":{}}\n", "jsonrpc"),
    ] {
        let e = answered_by(script).unwrap_err();
        assert!(
            matches!(&e, MhsError::Transport(m) if m.contains(needle)),
            "{needle:?}: {e:?}"
        );
    }
    // Another request's answer.
    let e = answered_by(b"{\"jsonrpc\":\"2.0\",\"id\":99,\"result\":{}}\n").unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(m) if m.contains("id mismatch")),
        "{e:?}"
    );
    // Neither result nor error; an error without a code.
    let e = answered_by(b"{\"jsonrpc\":\"2.0\",\"id\":1}\n").unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(m) if m.contains("no `result`")),
        "{e:?}"
    );
    let e = answered_by(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"message\":\"why\"}}\n")
        .unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(m) if m.contains("no code")),
        "{e:?}"
    );
    // A JSON-RPC error for this request: reported with its code and message.
    let e = answered_by(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32602,\"message\":\"unknown tool `x`\"}}\n").unwrap_err();
    assert_eq!(
        e,
        MhsError::Transport("mcp: server answered error -32602: unknown tool `x`".into())
    );
    // …and one for a request whose id the server could not read.
    let e = answered_by(b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32600,\"message\":\"line is longer than 16777216 bytes\"}}\n").unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(m) if m.contains("-32600")),
        "{e:?}"
    );
    // A tool result without `isError`, or without any text to read.
    for script in [
        &b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n"[..],
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"isError\":false,\"content\":[]}}\n",
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"isError\":false,\"content\":[{\"type\":\"image\",\"data\":\"...\"}]}}\n",
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"isError\":false,\"content\":[{\"type\":\"text\"}]}}\n",
    ] {
        let e = answered_by(script).unwrap_err();
        assert!(matches!(&e, MhsError::Transport(_)), "{e:?}");
    }
    // A result of the wrong shape is a fault, never a default value.
    let e = McpClient::new(StdioTransport::new(
        BufReader::new(Cursor::new(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"{\\\"device\\\":\\\"d\\\"}\"}],\"isError\":false}}\n".to_vec(),
        )),
        io::sink(),
    ))
    .read(&id(THERMAL), "bath.temperature")
    .unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(m) if m.contains("not a sample")),
        "{e:?}"
    );
    // An error text that is not `{kind, message}`.
    let e = answered_by(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"boom\"}],\"isError\":true}}\n").unwrap_err();
    assert!(
        matches!(&e, MhsError::Transport(m) if m.contains("not {kind, message}")),
        "{e:?}"
    );
}

// ──────────────────────────────────────────────────────────────────────
// The module docs are the protocol: their examples must be true
// ──────────────────────────────────────────────────────────────────────

#[test]
fn the_documented_examples_are_what_the_server_answers() {
    let doc = include_str!("../src/mcp/mod.rs");
    let mut examples = 0;
    for block in doc.split("```text").skip(1) {
        let block = block.split("```").next().unwrap();
        let mut server = fresh();
        let mut lines = block
            .lines()
            .map(|line| line.trim_start_matches("//!").trim())
            .filter(|line| !line.is_empty());
        while let Some(request) = lines.next() {
            let parsed: Value = serde_json::from_str(request)
                .unwrap_or_else(|e| panic!("a documented line is not JSON ({e}): {request}"));
            assert!(
                parsed.get("method").is_some(),
                "a documented response has no request before it: {request}"
            );
            let answered = server.handle_line(request);
            if parsed.get("id").is_none() {
                assert_eq!(
                    answered, None,
                    "a documented notification was answered: {request}"
                );
                examples += 1;
                continue;
            }
            let expected = lines.next().unwrap_or_else(|| {
                panic!("a documented request has no response line after it: {request}")
            });
            assert_eq!(
                answered.as_deref(),
                Some(expected),
                "the documented response to {request}"
            );
            examples += 1;
        }
    }
    assert!(examples >= 14, "{examples} documented examples");
}
