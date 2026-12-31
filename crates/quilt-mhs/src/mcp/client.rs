//! The client side: an [`MhsClient`] that reaches an [`McpServer`](super::McpServer) through
//! JSON-RPC, over any connection that can carry a request and its answer.
//!
//! [`McpTransport`] is the seam — one method, "send this request, give me
//! its result" — and [`McpClient`] is everything above it: each
//! [`MhsClient`] method becomes one `tools/call`. [`StdioTransport`] is
//! the MCP stdio transport over a byte stream, for a Rust program that
//! drives the server as a subprocess; a test implements the trait over
//! anything it likes.
//!
//! Like the wire client, this one adds no behaviour of its own except one
//! local refusal it cannot avoid: a value that has no JSON spelling (a
//! non-finite float) is refused before it is sent, because quietly encoding
//! it as `null` would make the device complain about the wrong thing.
//! [`MhsClient::disturb`] is refused locally as well, and always: MCP never
//! exposes fault injection (assumption A-15), so there is nothing to send.

use crate::mcp::codec::SampleJson;
use crate::mcp::json_type_name;
use crate::mcp::tools::Tool;
use crate::mhs::client::MhsClient;
use crate::mhs::types::*;
use crate::mhs::wire::MAX_LINE_BYTES;
use serde_json::{Map, Number, Value};
use std::io::{BufRead, Read, Write};

// ──────────────────────────────────────────────────────────────────────
// The seam
// ──────────────────────────────────────────────────────────────────────

/// What [`McpClient`] needs from a connection: one JSON-RPC request, and
/// the `result` of the response that answers it.
///
/// Deliberately this small, so that anything can be a connection — a pipe
/// to a subprocess, an in-memory server in a test, a message queue. A
/// connection that cannot get an answer reports [`MhsError::Transport`];
/// so does a response that carries a JSON-RPC `error`, because that means
/// the request itself was refused and there is no result to return.
pub trait McpTransport {
    /// Send `method` with `params` and return the `result` member of the
    /// server's response.
    fn request(&mut self, method: &str, params: Value) -> MhsResult<Value>;
}

// ──────────────────────────────────────────────────────────────────────
// The client
// ──────────────────────────────────────────────────────────────────────

/// A [`MhsClient`] whose every call is one `tools/call` on an MCP server.
///
/// Strictly one call per method: a call sends its request and does not
/// return until the answer arrives. An answer the server marks `isError`
/// comes back as the [`MhsError`] the device produced — the variant, with
/// its payloads, rebuilt from the error's `kind` and `message` (see
/// [`crate::mcp::codec::ToolError::to_mhs_error`]). An answer that does not
/// decode is an [`MhsError::Transport`], never a panic and never a silently
/// wrong value.
pub struct McpClient<T: McpTransport> {
    transport: T,
}

impl<T: McpTransport> McpClient<T> {
    /// A client that sends every request through `transport`.
    pub fn new(transport: T) -> Self {
        McpClient { transport }
    }

    /// The connection under the client, for a transport that has methods
    /// of its own.
    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    /// The `initialize` handshake, asking for `protocol_version`. Returns
    /// the server's whole `result`: `protocolVersion`, `capabilities` and
    /// `serverInfo`.
    pub fn initialize(&mut self, protocol_version: &str) -> MhsResult<Value> {
        let mut params = Map::new();
        params.insert(
            "protocolVersion".to_string(),
            Value::String(protocol_version.to_string()),
        );
        self.transport.request("initialize", Value::Object(params))
    }

    /// Everything `tools/list` says about every tool: name, description
    /// and `inputSchema`, in the server's order.
    pub fn list_tools(&mut self) -> MhsResult<Vec<Value>> {
        let result = self
            .transport
            .request("tools/list", Value::Object(Map::new()))?;
        result
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| {
                MhsError::Transport("mcp: tools/list result has no `tools` array".into())
            })
    }

    /// One tool call. Returns the JSON text of a successful result, decoded
    /// — `null` for a tool that returns nothing. An `isError` result is the
    /// device's error.
    pub fn call(&mut self, tool: Tool, arguments: Value) -> MhsResult<Value> {
        let mut params = Map::new();
        params.insert("name".into(), Value::String(tool.name().to_string()));
        params.insert("arguments".into(), arguments);
        let result = self
            .transport
            .request("tools/call", Value::Object(params))?;
        let is_error = match result.get("isError") {
            Some(Value::Bool(is_error)) => *is_error,
            _ => {
                return Err(MhsError::Transport(
                    "mcp: tool result has no boolean `isError`".into(),
                ))
            }
        };
        let text = text_of(&result)?;
        if is_error {
            let error =
                serde_json::from_str::<crate::mcp::codec::ToolError>(&text).map_err(|e| {
                    MhsError::Transport(format!("mcp: tool error is not {{kind, message}}: {e}"))
                })?;
            return Err(error.to_mhs_error());
        }
        serde_json::from_str(&text)
            .map_err(|e| MhsError::Transport(format!("mcp: tool result is not JSON: {e}")))
    }

    /// [`Self::call`], then decode the result into `T`. A result of the
    /// wrong shape is a transport fault — a server that answers `mhs_read`
    /// with something that is not a sample has misbehaved, and returning a
    /// default would hide it.
    fn decode<R: serde::de::DeserializeOwned>(
        &mut self,
        tool: Tool,
        arguments: Value,
        what: &str,
    ) -> MhsResult<R> {
        let result = self.call(tool, arguments)?;
        serde_json::from_value(result)
            .map_err(|e| MhsError::Transport(format!("mcp: result is not {what}: {e}")))
    }

    fn sample(&mut self, tool: Tool, arguments: Value) -> MhsResult<Sample> {
        let result = self.call(tool, arguments)?;
        let json = serde_json::from_value::<SampleJson>(result)
            .map_err(|e| MhsError::Transport(format!("mcp: result is not a sample: {e}")))?;
        Ok(json.into())
    }

    fn null(&mut self, tool: Tool, arguments: Value) -> MhsResult<()> {
        match self.call(tool, arguments)? {
            Value::Null => Ok(()),
            other => Err(MhsError::Transport(format!(
                "mcp: {} answered with {}, not null",
                tool.name(),
                json_type_name(&other)
            ))),
        }
    }
}

/// The text of a tool result: its `content`, every text block joined. A
/// result with no text block at all is a fault — an agent must always be
/// given something to read.
fn text_of(result: &Value) -> MhsResult<String> {
    let blocks = result
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| MhsError::Transport("mcp: tool result has no `content` array".into()))?;
    let mut text = String::new();
    let mut blocks_of_text = 0usize;
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        match block.get("text").and_then(Value::as_str) {
            Some(part) => {
                text.push_str(part);
                blocks_of_text += 1;
            }
            None => {
                return Err(MhsError::Transport(
                    "mcp: a text block of the tool result has no string `text`".into(),
                ))
            }
        }
    }
    if blocks_of_text == 0 {
        return Err(MhsError::Transport(
            "mcp: tool result has no text block".into(),
        ));
    }
    Ok(text)
}

/// A tool's arguments: an object with these members, in this order.
fn arguments(pairs: &[(&str, Value)]) -> Value {
    let mut arguments = Map::new();
    for (name, value) in pairs {
        arguments.insert((*name).to_string(), value.clone());
    }
    Value::Object(arguments)
}

/// `{device, channel}` as a tool's arguments.
fn target(device: &DeviceId, channel: &str) -> Value {
    arguments(&[
        ("device", Value::String(device.clone())),
        ("channel", Value::String(channel.to_string())),
    ])
}

/// `{device, channel, value}` as a tool's arguments, the value as a plain
/// scalar.
fn valued(device: &DeviceId, channel: &str, value: &MhsValue) -> Value {
    arguments(&[
        ("device", Value::String(device.clone())),
        ("channel", Value::String(channel.to_string())),
        ("value", value.to_json()),
    ])
}

/// A number for the wire, or — for `dt` only — its non-finite spelling.
fn number_or_spelling(x: f64) -> Value {
    match Number::from_f64(x) {
        Some(n) => Value::Number(n),
        None => Value::String(if x.is_nan() {
            "nan".to_string()
        } else if x > 0.0 {
            "inf".to_string()
        } else {
            "-inf".to_string()
        }),
    }
}

/// The reason a non-finite [`MhsValue::Float`] is refused locally.
const NON_FINITE: &str = "NaN and infinities have no JSON form; MCP cannot carry them";

fn refuse_non_finite(where_: &str, value: &MhsValue) -> MhsResult<()> {
    match value {
        MhsValue::Float(f) if !f.is_finite() => {
            Err(MhsError::BadValue(format!("{where_}: {f} {NON_FINITE}")))
        }
        _ => Ok(()),
    }
}

/// The message `disturb` gets, on every path.
pub const DISTURB_NOT_EXPOSED: &str = "fault injection is not exposed over MCP";

impl<T: McpTransport> MhsClient for McpClient<T> {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.decode(
            Tool::Discover,
            Value::Object(Map::new()),
            "a list of device ids",
        )
    }

    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        let mut arguments = Map::new();
        arguments.insert("device".into(), Value::String(device.clone()));
        self.decode(
            Tool::Manifest,
            Value::Object(arguments),
            "a device manifest",
        )
    }

    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.sample(Tool::Read, target(device, channel))
    }

    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        refuse_non_finite(&format!("{device}:{channel}"), &value)?;
        self.sample(Tool::Write, valued(device, channel, &value))
    }

    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        // Every step is checked and encoded before the request is written,
        // so a program with one unsendable step reaches no device at all —
        // unlike a direct call, where the device would run the steps before
        // it and then abort. Nothing partial is the safer half of that
        // difference.
        let mut encoded = Vec::with_capacity(steps.len());
        for (i, step) in steps.iter().enumerate() {
            refuse_non_finite(
                &format!("step {i} ({}:{})", step.device, step.channel),
                &step.value,
            )?;
            encoded.push(valued(&step.device, &step.channel, &step.value));
        }
        let mut arguments = Map::new();
        arguments.insert("steps".into(), Value::Array(encoded));
        self.decode(
            Tool::RunProgram,
            Value::Object(arguments),
            "a program receipt",
        )
    }

    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        let mut arguments = Map::new();
        arguments.insert("device".into(), Value::String(device.clone()));
        arguments.insert("reason".into(), Value::String(reason.to_string()));
        self.decode(Tool::Abort, Value::Object(arguments), "an abort receipt")
    }

    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.null(Tool::Grant, target(device, channel))
    }

    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.null(Tool::ReleaseGrant, target(device, channel))
    }

    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        let mut arguments = Map::new();
        arguments.insert("dt".into(), number_or_spelling(dt));
        let clock = self.call(Tool::Poll, Value::Object(arguments))?;
        clock
            .as_f64()
            .ok_or_else(|| MhsError::Transport("mcp: poll result is not a number".into()))
    }

    fn preflight(
        &mut self,
        device: &DeviceId,
        channel: &str,
        value: MhsValue,
    ) -> MhsResult<PreflightReport> {
        refuse_non_finite(&format!("{device}:{channel}"), &value)?;
        self.decode(
            Tool::Preflight,
            valued(device, channel, &value),
            "a preflight report",
        )
    }

    fn disturb(
        &mut self,
        _device: &DeviceId,
        _channel: &str,
        _value: MhsValue,
    ) -> MhsResult<Sample> {
        // Refused before anything is sent: there is no tool to call, and a
        // transport that found a way to send it would be the defect.
        Err(MhsError::Transport(DISTURB_NOT_EXPOSED.into()))
    }
}

// ──────────────────────────────────────────────────────────────────────
// The stdio transport
// ──────────────────────────────────────────────────────────────────────

/// The MCP stdio transport over any byte stream: a request is one JSON-RPC
/// line written to `W`, a response is one line read from `R`. Wrap
/// `stdin().lock()` and `stdout()` of a server subprocess for the real
/// thing.
///
/// Strictly stop-and-wait: a request is not answered before the next one
/// is written, and ids count up from 1 so that a response can be checked
/// against the request it claims to answer. A response with another id, a
/// line that is not JSON, a connection that closes before the answer, a
/// result that is missing — each is an [`MhsError::Transport`], never a
/// panic, never a hang and never a silently wrong value. A response line is
/// read to at most [`MAX_LINE_BYTES`] bytes, so a server that never sends a
/// newline cannot grow the client's memory without bound.
pub struct StdioTransport<R: BufRead, W: Write> {
    reader: R,
    writer: W,
    next_id: u64,
}

impl<R: BufRead, W: Write> StdioTransport<R, W> {
    /// A transport reading responses from `reader` and writing requests to
    /// `writer`. The first request has id 1.
    pub fn new(reader: R, writer: W) -> Self {
        StdioTransport {
            reader,
            writer,
            next_id: 1,
        }
    }

    /// Ids count up from 1. The space is 2^64 requests wide; exhausting it
    /// is reported, not wrapped — a reused id could match a stale response.
    fn next_id(&mut self) -> MhsResult<u64> {
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .ok_or_else(|| MhsError::Transport("mcp: request ids exhausted".into()))?;
        Ok(id)
    }

    /// Read exactly one response line, never more than [`MAX_LINE_BYTES`]
    /// bytes of it. End of input before any byte is the connection closing;
    /// anything else that goes wrong reading is an io error, and both are
    /// reported as [`MhsError::Transport`].
    fn read_response(&mut self) -> MhsResult<Value> {
        let mut bytes = Vec::new();
        let read = (&mut self.reader)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)?;
        if read == 0 {
            return Err(MhsError::Transport("mcp: connection closed".into()));
        }
        if bytes.len() > MAX_LINE_BYTES && bytes.last() != Some(&b'\n') {
            return Err(MhsError::Transport(format!(
                "mcp: response line is longer than {MAX_LINE_BYTES} bytes"
            )));
        }
        let line = String::from_utf8(bytes)
            .map_err(|_| MhsError::Transport("mcp: response is not UTF-8".into()))?;
        serde_json::from_str(line.trim())
            .map_err(|e| MhsError::Transport(format!("mcp: response is not JSON: {e}")))
    }
}

impl<R: BufRead, W: Write> McpTransport for StdioTransport<R, W> {
    fn request(&mut self, method: &str, params: Value) -> MhsResult<Value> {
        let id = self.next_id()?;
        let mut request = Map::new();
        request.insert("jsonrpc".into(), Value::String("2.0".to_string()));
        request.insert(
            "id".into(),
            Value::Number(Number::from(id)), // a u64 always has a JSON spelling
        );
        request.insert("method".into(), Value::String(method.to_string()));
        request.insert("params".into(), params);
        let mut line = serde_json::to_string(&Value::Object(request))
            .map_err(|e| MhsError::Transport(format!("mcp: request could not be encoded: {e}")))?;
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        self.writer.flush()?;
        interpret(id, self.read_response()?)
    }
}

/// Check a response against the request it claims to answer, and turn it
/// into the client's view: the `result`, or the failure.
fn interpret(id: u64, response: Value) -> MhsResult<Value> {
    let response = match response {
        Value::Object(response) => response,
        _ => {
            return Err(MhsError::Transport(
                "mcp: response is not a JSON object".into(),
            ))
        }
    };
    if response.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(MhsError::Transport(
            "mcp: response does not say `jsonrpc: \"2.0\"`".into(),
        ));
    }
    let error = response.get("error").filter(|e| !e.is_null());
    match response.get("id") {
        Some(Value::Number(number)) if number.as_u64() == Some(id) => {}
        // A server that could not read the request's id answers with
        // `null`; the error it carries is the better account of why.
        Some(Value::Null) if error.is_some() => {}
        _ => return Err(MhsError::Transport("mcp: response id mismatch".into())),
    }
    if let Some(error) = error {
        let code = error.get("code").and_then(Value::as_i64);
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("no message");
        return Err(MhsError::Transport(match code {
            Some(code) => format!("mcp: server answered error {code}: {message}"),
            None => format!("mcp: server answered an error with no code: {message}"),
        }));
    }
    response
        .get("result")
        .cloned()
        .ok_or_else(|| MhsError::Transport("mcp: response has no `result` member".into()))
}
