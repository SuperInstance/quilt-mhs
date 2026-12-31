//! The MCP server: the Model Context Protocol over stdio (JSON-RPC 2.0,
//! one message per line), which exposes an MHS transport as tools an agent
//! harness can call (assumption **A-17** in `MHS-SPEC-WATCH.md`; the
//! announcement names MCP as the headline mechanism, F3 and F9). Claude can
//! drive the mock lab through it today.
//!
//! [`McpServer`] serves any
//! [`MhsClient`](crate::mhs::client::MhsClient) and adds no behaviour of
//! its own: a tool call returns exactly what the same call on the client
//! behind the server returns, error variant and payload included.
//! `tests/mcp.rs`
//! proves that the way `tests/wire.rs` proves the wire — by running the
//! conformance suite directly and through MCP and comparing the reports
//! character for character — so an agent harness sees the same physics a
//! Rust program does.
//!
//! The server is **transport-agnostic**. It is built over the mock lab
//! today; tomorrow the same server serves a wire client, a device loaded
//! from JSON, an audit-logged client or the real SDK, because all of them
//! implement [`MhsClient`](crate::mhs::client::MhsClient), and that is the
//! only thing the server knows.
//!
//! **There is no `mhs_disturb`, and there never will be.** Fault injection
//! (assumption **A-15**) sets a channel without asking the envelope,
//! because physics does not ask permission; an agent that could call it
//! could step around every limit a device enforces. The server has no
//! constructor that switches it on, `tools/call` for it is an unknown tool,
//! and [`disturb`](crate::mhs::client::MhsClient::disturb) is refused
//! without anything being sent.
//!
//! # Pointing a harness at it
//!
//! The command-line crate serves the mock lab: `quilt-mhs mcp` (build with
//! `cargo build -p quilt-mhs-cli`). A harness configuration that spawns a
//! command — Claude Desktop's `claude_desktop_config.json`, Cursor's
//! `mcp.json`, and most others — only needs the binary's path:
//!
//! ```json
//! { "mcpServers": { "quilt-mhs": { "command": "/path/to/quilt-mhs", "args": ["mcp"] } } }
//! ```
//!
//! `docs/AGENT-GUIDE.md` walks through a whole session.
//!
//! # Framing
//!
//! UTF-8, one JSON object per line, lines end with `\n` (a trailing `\r` is
//! tolerated). The server reads requests from its input and writes
//! responses to its output — stdin and stdout for a real harness — and
//! writes nothing else to the output: no logs, ever, because a harness
//! parses every byte of it as protocol.
//!
//! - **Request** — `{"jsonrpc": "2.0", "id": <string or number>,
//!   "method": "<name>", "params": {...}}`. `params` may be omitted.
//! - **Notification** — a request without `id` (or with `"id": null`, as
//!   on the wire). The server acts on it when it can and never answers it —
//!   not even with an error. If you need to know what happened, send a
//!   request.
//! - **Response** — `{"jsonrpc": "2.0", "id": <the request's id>, "result":
//!   <json>}` or `{"jsonrpc": "2.0", "id": <id or null>, "error": {"code":
//!   <int>, "message": "<text>"}}`. Exactly one line, answering exactly one
//!   request.
//!
//! A line that is blank or whitespace only produces nothing. The server
//! keeps no session: `initialize` is answered but no method requires it
//! first. Other members of a request object than `jsonrpc`, `id`, `method`
//! and `params` are ignored, and so is a `params._meta` member (MCP's
//! progress token: this server reports no progress).
//!
//! # Methods
//!
//! | Method | Params | Result |
//! |---|---|---|
//! | `initialize` | `{protocolVersion?, capabilities?, clientInfo?}` (none is checked) | `{protocolVersion, capabilities, serverInfo}` — the client's `protocolVersion` echoed when it is a string, else `"2025-06-18"`; `capabilities` is `{"tools": {"listChanged": false}}`; `serverInfo` is `{"name": "quilt-mhs", "version": <crate version>}` |
//! | `notifications/initialized` | — | nothing: a notification |
//! | `ping` | none | `{}` |
//! | `tools/list` | none | `{"tools": [...]}` — the ten tools below, each `{name, description, inputSchema}` |
//! | `tools/call` | `{name, arguments?}` | a tool result (below) |
//!
//! Any other method is `-32601`. `ping` and `tools/list` take no
//! parameters; a parameter is `-32602`.
//!
//! # Tools
//!
//! Each tool's `inputSchema` is generated from the Rust struct its
//! arguments are decoded into, so the schema an agent is shown cannot
//! drift from what the server accepts; every one of them is an object with
//! `additionalProperties: false`. Values are plain JSON scalars (below).
//!
//! | Tool | Arguments | Result | Safety note |
//! |---|---|---|---|
//! | `mhs_discover` | `{}` | the device ids | reading only |
//! | `mhs_manifest` | `{device}` | the device's manifest, exactly as it declares it | reading only; run `validate()` before trusting it |
//! | `mhs_read` | `{device, channel}` | a sample `{device, channel, value, t}` | reads are pure |
//! | `mhs_write` | `{device, channel, value}` | a sample | **the device enforces its envelope; a `safety_violation`, `grant_required` or `aborted` result must not be retried blindly** — change the value, take a grant, or ask an operator |
//! | `mhs_run_program` | `{steps: [{device, channel, value}...]}` | a receipt `{accepted_steps, completed, abort_reason}` | all-or-abort: the first refused step latches every device the program touched; `completed: false` must not be retried blindly |
//! | `mhs_abort` | `{device, reason}` | a receipt `{device, reason, latched}` | final for an agent: no tool clears the latch, only a human operator does |
//! | `mhs_grant` | `{device, channel}` | `null` | the interlock for a destructive channel; hold it only for the action you are about to take |
//! | `mhs_release_grant` | `{device, channel}` | `null` | idempotent; an abort drops every grant too |
//! | `mhs_preflight` | `{device, channel, value}` | `{accepted, violations, requires_grant}` | a prediction from the manifest, not a permission; `mhs_write` decides |
//! | `mhs_poll` | `{dt}` | the device clock | for simulated transports, whose devices only move when time is stepped |
//!
//! # Values
//!
//! A `value` is always a JSON scalar — a number, a string, a boolean or
//! `null` — never an array, an object or a tagged form such as
//! `{"Float": 65.0}`, which are `-32602` before the device is called. The
//! spelling is preserved exactly as on the wire: `65` is an integer and
//! `65.0` a float, and a double crosses exactly (the crate enables
//! serde_json's `float_roundtrip`). `null` is a value; the device refuses it
//! per channel.
//!
//! JSON has no spelling for NaN or ±∞, so a non-finite value cannot be sent
//! at all — [`McpClient`] refuses one locally rather than encoding it as
//! `null` — with the one exception the wire makes too: `mhs_poll` accepts a
//! non-finite `dt` spelled `"nan"`, `"inf"` or `"-inf"` (any letter case,
//! and no other string), because a device must be able to *refuse* a
//! non-finite tick and a harness must be able to ask (conformance C17). The
//! device always answers such a tick `not_monotonic`.
//!
//! # Errors
//!
//! Two kinds, for two different audiences.
//!
//! A malformed request is a **JSON-RPC error**, for the harness:
//!
//! | Code | When | `id` of the response |
//! |---|---|---|
//! | `-32700` | the line is not JSON, or not UTF-8 | `null` |
//! | `-32600` | not an object; `jsonrpc` missing or not `"2.0"`; `method` missing or not a string; `id` neither a string nor a number (the response to that one has `id: null`); a line longer than [`MAX_LINE_BYTES`] | the request's, when it could be read |
//! | `-32601` | the method is not one of the table above | the request's |
//! | `-32602` | `params` or `params.arguments` is not an object, a member is unexpected, the tool is unknown, or an argument is missing, extra or of the wrong shape | the request's |
//! | `-32603` | the server failed on a well-formed request | the request's |
//!
//! A well-formed call the device refused is a **tool result** with
//! `isError: true`, for the agent, because the agent's next move depends on
//! why the device said no. The text is the JSON of
//! `{"kind": "<snake_case>", "message": "<Display>"}`
//! ([`ToolError`]) — here, 150 on a bath whose setpoint stops at 100:
//!
//! ```text
//! {"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mhs_write","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint","value":150.0}}}
//! {"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"{\"kind\":\"safety_violation\",\"message\":\"safety violation on mock-thermal-01:bath.setpoint: value Float(150.0) outside declared range (0.0, 100.0)\"}"}],"isError":true}}
//! ```
//!
//! `kind` is the wire's vocabulary — `unknown`, `safety_violation`,
//! `grant_required`, `aborted`, `bad_value`, `not_monotonic`, `transport` —
//! so an agent that learned it on the wire already knows it here. The
//! three an agent must not retry blindly are `safety_violation`,
//! `grant_required` and `aborted`
//! ([`MhsError::is_safety`](crate::mhs::types::MhsError::is_safety)).
//!
//! # Limits
//!
//! [`McpServer::handle_line`] takes the line it is given, whatever its
//! length. [`McpServer::serve`] reads lines itself and refuses one longer
//! than [`MAX_LINE_BYTES`] (answering `-32600` and continuing), so a client
//! that never sends a newline cannot make the server buffer without bound.
//! Responses are never pipelined and the client never sends a second
//! request before the first is answered.
//!
//! # Examples
//!
//! Each example is one request line and the response a fresh
//! [`MockMHS`](crate::mhs::mock::MockMHS) lab gives it; where two requests
//! share an example they share a server. `tests/mcp.rs` feeds these exact
//! lines to the server, so they cannot drift.
//!
//! The handshake, and a notification that is not answered:
//!
//! ```text
//! {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"example","version":"0"}}}
//! {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"quilt-mhs","version":"0.2.0"}}}
//! {"jsonrpc":"2.0","method":"notifications/initialized"}
//! {"jsonrpc":"2.0","id":2,"method":"ping"}
//! {"jsonrpc":"2.0","id":2,"result":{}}
//! ```
//!
//! `mhs_discover`:
//!
//! ```text
//! {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mhs_discover","arguments":{}}}
//! {"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"[\"mock-arm-01\",\"mock-incubator-01\",\"mock-laser-01\",\"mock-microscope-01\",\"mock-plate-handler-01\",\"mock-thermal-01\"]"}],"isError":false}}
//! ```
//!
//! `mhs_read` of the bath:
//!
//! ```text
//! {"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":"mock-thermal-01","channel":"bath.temperature"}}}
//! {"jsonrpc":"2.0","id":4,"result":{"content":[{"type":"text","text":"{\"device\":\"mock-thermal-01\",\"channel\":\"bath.temperature\",\"value\":22.0,\"t\":0.0}"}],"isError":false}}
//! ```
//!
//! `mhs_write` 65, then 150 — refused by the device, as a tool result:
//!
//! ```text
//! {"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"mhs_write","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint","value":65.0}}}
//! {"jsonrpc":"2.0","id":5,"result":{"content":[{"type":"text","text":"{\"device\":\"mock-thermal-01\",\"channel\":\"bath.setpoint\",\"value\":65.0,\"t\":0.0}"}],"isError":false}}
//! {"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"mhs_write","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint","value":150.0}}}
//! {"jsonrpc":"2.0","id":6,"result":{"content":[{"type":"text","text":"{\"kind\":\"safety_violation\",\"message\":\"safety violation on mock-thermal-01:bath.setpoint: value Float(150.0) outside declared range (0.0, 100.0)\"}"}],"isError":true}}
//! ```
//!
//! `mhs_grant`, then a write to the channel it unlocks, then
//! `mhs_release_grant`:
//!
//! ```text
//! {"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"mhs_grant","arguments":{"device":"mock-arm-01","channel":"gripper.cmd"}}}
//! {"jsonrpc":"2.0","id":7,"result":{"content":[{"type":"text","text":"null"}],"isError":false}}
//! {"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"mhs_write","arguments":{"device":"mock-arm-01","channel":"gripper.cmd","value":0.5}}}
//! {"jsonrpc":"2.0","id":8,"result":{"content":[{"type":"text","text":"{\"device\":\"mock-arm-01\",\"channel\":\"gripper.cmd\",\"value\":0.5,\"t\":0.0}"}],"isError":false}}
//! ```
//!
//! `mhs_poll`, and a non-finite tick refused by the device:
//!
//! ```text
//! {"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mhs_poll","arguments":{"dt":0.5}}}
//! {"jsonrpc":"2.0","id":9,"result":{"content":[{"type":"text","text":"0.5"}],"isError":false}}
//! {"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"mhs_poll","arguments":{"dt":"nan"}}}
//! {"jsonrpc":"2.0","id":10,"result":{"content":[{"type":"text","text":"{\"kind\":\"not_monotonic\",\"message\":\"clock only advances\"}"}],"isError":true}}
//! ```
//!
//! A tool that does not exist, and a malformed request:
//!
//! ```text
//! {"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"mhs_disturb","arguments":{"device":"mock-laser-01","channel":"lock.state","value":2}}}
//! {"jsonrpc":"2.0","id":11,"error":{"code":-32602,"message":"unknown tool `mhs_disturb`; the tools are mhs_discover, mhs_manifest, mhs_read, mhs_write, mhs_run_program, mhs_abort, mhs_grant, mhs_release_grant, mhs_preflight, mhs_poll"}}
//! {"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"mhs_read","arguments":[]}}
//! {"jsonrpc":"2.0","id":12,"error":{"code":-32602,"message":"`params.arguments` must be an object, not an array"}}
//! ```
//!
//! # A client
//!
//! [`McpClient`] is the other direction: an
//! [`MhsClient`](crate::mhs::client::MhsClient) whose every
//! method is one `tools/call`, over anything that implements
//! [`McpTransport`] — [`StdioTransport`] for a server subprocess, or a
//! test's in-memory connection.
//!
//! ```no_run
//! use std::io::{stdin, stdout, BufReader};
//! use quilt_mhs::mcp::{McpClient, StdioTransport};
//! use quilt_mhs::mhs::client::MhsClient;
//! use quilt_mhs::mhs::types::MhsValue;
//!
//! # fn main() -> quilt_mhs::mhs::types::MhsResult<()> {
//! // The server is a subprocess whose stdin and stdout are this pipe.
//! # let (reader, writer) = (stdin(), stdout());
//! let mut client = McpClient::new(StdioTransport::new(BufReader::new(reader), writer));
//! client.initialize("2025-06-18")?;
//! let sample = client.read(&"mock-thermal-01".to_string(), "bath.temperature")?;
//! assert_eq!(sample.value, MhsValue::Float(22.0));
//! # Ok(())
//! # }
//! ```

mod client;
mod codec;
mod server;
mod tools;

pub use client::{McpClient, McpTransport, StdioTransport, DISTURB_NOT_EXPOSED};
pub use codec::{SampleJson, ToolError};
pub use server::{
    McpServer, RpcError, INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND,
    PARSE_ERROR, PROTOCOL_VERSION, SERVER_NAME,
};
pub use tools::{Tool, ToolDefinition};

pub use crate::mhs::wire::MAX_LINE_BYTES;

/// What a JSON value is called in an error message: `json_type_name(&json!(5))`
/// is `"a number"`.
pub(crate) fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}
