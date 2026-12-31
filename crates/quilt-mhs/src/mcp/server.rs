//! The server side: JSON-RPC 2.0 framing, the methods, and how a
//! `tools/call` becomes a call on the [`MhsClient`] behind the server.

use crate::mcp::codec::{compact, SampleJson, ToolError};
use crate::mcp::json_type_name;
use crate::mcp::tools::{
    AbortArgs, DiscoverArgs, GrantArgs, ManifestArgs, PollArgs, PreflightArgs, ReadArgs,
    RunProgramArgs, Tool, ToolDefinition, WriteArgs,
};
use crate::mhs::client::MhsClient;
use crate::mhs::types::*;
use crate::mhs::wire::MAX_LINE_BYTES;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use std::io::{self, BufRead, Read, Write};

/// The MCP protocol version this server speaks, and the one it answers
/// with when a client's `initialize` does not name a version.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// The `serverInfo.name` this server reports.
pub const SERVER_NAME: &str = "quilt-mhs";

/// JSON-RPC error code: the line is not JSON.
pub const PARSE_ERROR: i64 = -32700;

/// JSON-RPC error code: the line is not a JSON-RPC 2.0 request object —
/// not an object, `jsonrpc` is missing or not `"2.0"`, `method` is missing
/// or not a string, `id` is neither a string nor a number.
pub const INVALID_REQUEST: i64 = -32600;

/// JSON-RPC error code: the method is not one this server implements.
pub const METHOD_NOT_FOUND: i64 = -32601;

/// JSON-RPC error code: the parameters are not the ones the method takes —
/// `params` or `params.arguments` is not an object, a member is unexpected,
/// the tool is unknown, or an argument is missing, extra or of the wrong
/// shape. Checked before the device is called.
pub const INVALID_PARAMS: i64 = -32602;

/// JSON-RPC error code: the server failed while handling a well-formed
/// request. A device error is never this: it is a tool result with
/// `isError: true`.
pub const INTERNAL_ERROR: i64 = -32603;

/// A JSON-RPC error object, as the `error` member of a failed response:
/// `code` and `message`, and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    /// One of the five codes this module defines as constants.
    pub code: i64,
    /// For a human: what was wrong with the request.
    pub message: String,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        RpcError {
            code,
            message: message.into(),
        }
    }
}

// ──────────────────────────────────────────────────────────────────────
// The server
// ──────────────────────────────────────────────────────────────────────

/// One end of an MCP stdio connection: answers JSON-RPC lines for a client.
///
/// Built with [`McpServer::new`], and there is no other way to build it:
/// fault injection is never exposed (assumption A-15). There is no
/// `mhs_disturb` tool, no way to switch one on, and no method that reaches
/// [`MhsClient::disturb`] — an agent that could call it could step around
/// every limit the device enforces.
///
/// The server is transport-agnostic: it serves any [`MhsClient`] — the mock
/// lab today, a wire client, a device loaded from JSON or the real SDK
/// tomorrow — and adds no behaviour of its own. A tool call returns what
/// the client behind the server returns, error variant and payload
/// included; `tests/mcp.rs` proves it by running the conformance suite both
/// ways and comparing the reports character for character.
///
/// It keeps no session state: `initialize` is answered, but no method
/// requires it to have been called first.
pub struct McpServer<C: MhsClient> {
    client: C,
}

impl<C: MhsClient> McpServer<C> {
    /// A server for `client`. Fault injection is never exposed.
    pub fn new(client: C) -> Self {
        McpServer { client }
    }

    /// The client behind the server, for everything the protocol
    /// deliberately has no tool for: an operator clearing a latch
    /// (`MockMHS::clear_abort`), reading the journal, inspecting state.
    pub fn client_mut(&mut self) -> &mut C {
        &mut self.client
    }

    /// Handle one JSON-RPC line and return the response line, without its
    /// trailing newline; `None` for a blank line or a notification.
    ///
    /// Never panics, whatever the line holds: malformed input is answered
    /// with a JSON-RPC error (or, for a notification, silently dropped),
    /// never propagated as a panic. The line may carry a trailing newline.
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        answer(&mut self.client, line)
    }

    /// Serve until end of input: read a line, answer it, write the response
    /// line and flush, repeat. Returns the `io::Error` that stopped the
    /// loop, or `Ok(())` when the input ended cleanly. Writes nothing to
    /// the output but JSON-RPC response lines — no logs.
    pub fn serve<R: BufRead, W: Write>(&mut self, input: R, output: W) -> io::Result<()> {
        serve_loop(&mut self.client, input, output)
    }
}

fn serve_loop<C: MhsClient + ?Sized, R: BufRead, W: Write>(
    client: &mut C,
    mut input: R,
    mut output: W,
) -> io::Result<()> {
    loop {
        // Read at most one byte past the limit: a full line that ends in a
        // newline within the budget is fine; hitting the budget without one
        // means the line is too long.
        let mut bytes = Vec::new();
        let read = (&mut input)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)?;
        if read == 0 {
            return Ok(()); // clean end of input
        }
        if read > MAX_LINE_BYTES && bytes.last() != Some(&b'\n') {
            // Discard the rest of the oversized line and say so. It was
            // never parsed, so there is no id to echo.
            discard_rest_of_line(&mut input)?;
            write_line(
                &mut output,
                &encode(
                    Id::Null,
                    Err(RpcError::new(
                        INVALID_REQUEST,
                        format!("line is longer than {MAX_LINE_BYTES} bytes"),
                    )),
                ),
            )?;
            continue;
        }
        // Strict UTF-8: a line that is not UTF-8 is not a protocol line,
        // and replacing its bad bytes would turn garbage into a request.
        let response = match String::from_utf8(bytes) {
            Ok(line) => answer(client, &line),
            Err(_) => Some(encode(
                Id::Null,
                Err(RpcError::new(PARSE_ERROR, "line is not valid UTF-8")),
            )),
        };
        if let Some(response) = response {
            write_line(&mut output, &response)?;
        }
    }
}

/// Throw away everything up to and including the next newline (or end of
/// input) without buffering it: a line that was already too long must not
/// be held in memory while it is being skipped. Goes through the buffer,
/// byte-precisely, so the request that follows on the same buffer is left
/// where the next iteration of the loop can read it.
fn discard_rest_of_line<R: BufRead>(input: &mut R) -> io::Result<()> {
    loop {
        let (take, done) = {
            let buffered = input.fill_buf()?;
            match buffered.iter().position(|&b| b == b'\n') {
                Some(i) => (i + 1, true),
                None => (buffered.len(), false),
            }
        };
        input.consume(take);
        if done || take == 0 {
            return Ok(()); // reached the newline, or end of input
        }
    }
}

fn write_line<W: Write>(output: &mut W, line: &str) -> io::Result<()> {
    output.write_all(line.as_bytes())?;
    output.write_all(b"\n")?;
    output.flush()
}

// ──────────────────────────────────────────────────────────────────────
// Responses
// ──────────────────────────────────────────────────────────────────────

/// The `id` of a response: the request's, echoed as it was sent, or `null`
/// when it could not be read.
#[derive(Serialize)]
#[serde(untagged)]
enum Id {
    Null,
    Number(Number),
    String(String),
}

/// The `result` of a successful response. Serialized by each variant's own
/// impl — members in declaration order — rather than through a
/// `serde_json::Value`, whose members come out reordered.
#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Initialize(InitializeResult),
    Tools(ToolsList),
    Tool(ToolResult),
    /// `ping`: an empty object.
    Empty {},
}

/// A response as MCP carries it: `jsonrpc`, `id`, and either `result` or
/// `error` — never both, never neither.
#[derive(Serialize)]
struct Response {
    jsonrpc: &'static str,
    id: Id,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Reply>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<RpcError>,
}

/// What the server says if a response cannot be encoded. It cannot happen
/// for the values this module puts in a response, but a response is always
/// owed, so there is no `unwrap` on the encoding path.
const ENCODING_FAILED: &str = r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"mcp: response could not be encoded"}}"#;

fn encode(id: Id, outcome: Result<Reply, RpcError>) -> String {
    let response = match outcome {
        Ok(result) => Response {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        },
        Err(error) => Response {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(error),
        },
    };
    serde_json::to_string(&response).unwrap_or_else(|e| {
        let fallback = Response {
            jsonrpc: "2.0",
            id: Id::Null,
            result: None,
            error: Some(RpcError::new(
                INTERNAL_ERROR,
                format!("mcp: response could not be encoded: {e}"),
            )),
        };
        serde_json::to_string(&fallback).unwrap_or_else(|_| ENCODING_FAILED.to_string())
    })
}

/// A result of `initialize`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitializeResult {
    protocol_version: String,
    capabilities: Capabilities,
    server_info: ServerInfo,
}

#[derive(Serialize)]
struct Capabilities {
    tools: ToolsCapability,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolsCapability {
    list_changed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ServerInfo {
    name: &'static str,
    version: &'static str,
}

/// The outcome of a tool call as the agent sees it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolResult {
    content: Vec<ContentBlock>,
    is_error: bool,
}

#[derive(Serialize)]
struct ContentBlock {
    #[serde(rename = "type")]
    kind: &'static str,
    text: String,
}

/// What a tool call produced: the text of the result, and whether it is a
/// device error the agent must read rather than the tool's normal answer.
struct ToolOutcome {
    text: String,
    is_error: bool,
}

impl ToolOutcome {
    fn ok(text: String) -> Self {
        ToolOutcome {
            text,
            is_error: false,
        }
    }

    fn error(error: &MhsError) -> Self {
        ToolOutcome {
            text: ToolError::from_error(error).text(),
            is_error: true,
        }
    }

    fn into_result(self) -> ToolResult {
        ToolResult {
            content: vec![ContentBlock {
                kind: "text",
                text: self.text,
            }],
            is_error: self.is_error,
        }
    }
}

// ──────────────────────────────────────────────────────────────────────
// Handling a line
// ──────────────────────────────────────────────────────────────────────

/// Parse one line, act on it, and encode its response; `None` for a blank
/// line or a notification. Validation runs in a fixed order so the same
/// malformed line always gets the same answer: JSON, object, `id`,
/// `jsonrpc`, `method`, `params`, then the method's own parameters — all
/// before the device is called.
fn answer<C: MhsClient + ?Sized>(client: &mut C, line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }

    let parsed = match serde_json::from_str::<Value>(line) {
        Ok(parsed) => parsed,
        Err(e) => {
            return Some(encode(
                Id::Null,
                Err(RpcError::new(PARSE_ERROR, format!("line is not JSON: {e}"))),
            ))
        }
    };
    let mut request = match parsed {
        Value::Object(request) => request,
        other => {
            return Some(encode(
                Id::Null,
                Err(RpcError::new(
                    INVALID_REQUEST,
                    format!(
                        "request must be a JSON object, not {}",
                        json_type_name(&other)
                    ),
                )),
            ))
        }
    };

    // The id decides whether a response is owed at all, so it comes first.
    // An `id` that is `null`, as on the wire, is a notification too: a
    // response to it could not be told from the response JSON-RPC reserves
    // for a request whose id could not be read.
    let id = match request.remove("id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => Some(Id::String(id)),
        Some(Value::Number(number)) => Some(Id::Number(number)),
        Some(other) => {
            return Some(encode(
                Id::Null,
                Err(RpcError::new(
                    INVALID_REQUEST,
                    format!(
                        "`id` must be a string or a number, not {}",
                        json_type_name(&other)
                    ),
                )),
            ))
        }
    };

    let outcome = handle(client, request);
    // A notification is acted on above and never answered, whatever
    // happened: not even an error may come back for it.
    id.map(|id| encode(id, outcome))
}

/// The `jsonrpc`, `method` and `params` members of a request object that
/// has already lost its `id`, in that order, then the method itself.
fn handle<C: MhsClient + ?Sized>(
    client: &mut C,
    mut request: Map<String, Value>,
) -> Result<Reply, RpcError> {
    match request.remove("jsonrpc") {
        Some(Value::String(version)) if version == "2.0" => {}
        Some(other) => {
            return Err(RpcError::new(
                INVALID_REQUEST,
                format!(
                    "`jsonrpc` must be the string \"2.0\", not {}",
                    json_type_name(&other)
                ),
            ))
        }
        None => {
            return Err(RpcError::new(
                INVALID_REQUEST,
                "request has no `jsonrpc` member; it must be \"2.0\"",
            ))
        }
    }
    let method = match request.remove("method") {
        Some(Value::String(method)) => method,
        Some(other) => {
            return Err(RpcError::new(
                INVALID_REQUEST,
                format!("`method` must be a string, not {}", json_type_name(&other)),
            ))
        }
        None => {
            return Err(RpcError::new(
                INVALID_REQUEST,
                "request has no `method` member",
            ))
        }
    };
    let mut params = match request.remove("params") {
        None => Map::new(),
        Some(Value::Object(params)) => params,
        Some(other) => {
            return Err(RpcError::new(
                INVALID_PARAMS,
                format!("`params` must be an object, not {}", json_type_name(&other)),
            ))
        }
    };
    // `_meta` is the one member MCP allows on any request (it carries a
    // progress token). This server reports no progress, so there is nothing
    // to act on; it is dropped before the parameters are checked.
    params.remove("_meta");

    match method.as_str() {
        "initialize" => initialize(&params),
        // `ping` answers an empty object: the request came back, which is
        // all it asks.
        "ping" => {
            no_params("ping", &params)?;
            Ok(Reply::Empty {})
        }
        "tools/list" => {
            no_params("tools/list", &params)?;
            Ok(Reply::Tools(ToolsList {
                tools: Tool::ALL.iter().map(|tool| tool.definition()).collect(),
            }))
        }
        "tools/call" => call(client, params),
        unknown => Err(RpcError::new(
            METHOD_NOT_FOUND,
            format!("unknown method `{unknown}`"),
        )),
    }
}

#[derive(Serialize)]
struct ToolsList {
    tools: Vec<ToolDefinition>,
}

fn no_params(method: &str, params: &Map<String, Value>) -> Result<(), RpcError> {
    match params.keys().next() {
        Some(unexpected) => Err(RpcError::new(
            INVALID_PARAMS,
            format!("`{method}` takes no parameters; got `{unexpected}`"),
        )),
        None => Ok(()),
    }
}

/// `initialize`: the protocol version the client asked for, when it asked
/// for one; the server's capabilities (tools, a fixed list); and who this
/// is. Nothing is validated beyond that — a client's own capabilities are
/// its business, and this server sends it no requests.
fn initialize(params: &Map<String, Value>) -> Result<Reply, RpcError> {
    let protocol_version = match params.get("protocolVersion") {
        Some(Value::String(version)) => version.clone(),
        _ => PROTOCOL_VERSION.to_string(),
    };
    Ok(Reply::Initialize(InitializeResult {
        protocol_version,
        capabilities: Capabilities {
            tools: ToolsCapability {
                list_changed: false,
            },
        },
        server_info: ServerInfo {
            name: SERVER_NAME,
            version: env!("CARGO_PKG_VERSION"),
        },
    }))
}

/// `tools/call`: `params` is `{name, arguments}` (either may be absent —
/// `arguments` then means `{}`), checked before the tool is looked up so
/// that a malformed call never reaches a device.
fn call<C: MhsClient + ?Sized>(
    client: &mut C,
    mut params: Map<String, Value>,
) -> Result<Reply, RpcError> {
    if let Some(unexpected) = params
        .keys()
        .find(|key| !matches!(key.as_str(), "name" | "arguments"))
    {
        return Err(RpcError::new(
            INVALID_PARAMS,
            format!("`params` has an unexpected member `{unexpected}`"),
        ));
    }
    let name = match params.remove("name") {
        Some(Value::String(name)) => name,
        Some(other) => {
            return Err(RpcError::new(
                INVALID_PARAMS,
                format!(
                    "`params.name` must be a string, not {}",
                    json_type_name(&other)
                ),
            ))
        }
        None => return Err(RpcError::new(INVALID_PARAMS, "`params` has no `name`")),
    };
    let arguments = match params.remove("arguments") {
        None => Map::new(),
        Some(Value::Object(arguments)) => arguments,
        Some(other) => {
            return Err(RpcError::new(
                INVALID_PARAMS,
                format!(
                    "`params.arguments` must be an object, not {}",
                    json_type_name(&other)
                ),
            ))
        }
    };
    let tool = Tool::from_name(&name).ok_or_else(|| {
        let offered: Vec<&str> = Tool::ALL.iter().map(|tool| tool.name()).collect();
        RpcError::new(
            INVALID_PARAMS,
            format!(
                "unknown tool `{name}`; the tools are {}",
                offered.join(", ")
            ),
        )
    })?;
    Ok(Reply::Tool(
        dispatch(client, tool, arguments)?.into_result(),
    ))
}

/// Decode a tool's arguments into the struct its schema was generated
/// from, or report the first argument that is not as the tool needs.
fn decode<T: serde::de::DeserializeOwned>(tool: Tool, arguments: Value) -> Result<T, RpcError> {
    serde_json::from_value(arguments).map_err(|e| {
        RpcError::new(
            INVALID_PARAMS,
            format!("invalid arguments for `{}`: {}", tool.name(), e),
        )
    })
}

/// Call the client for one tool whose arguments are about to be decoded.
/// Arguments are decoded first, so a malformed call reaches no device.
fn dispatch<C: MhsClient + ?Sized>(
    client: &mut C,
    tool: Tool,
    arguments: Map<String, Value>,
) -> Result<ToolOutcome, RpcError> {
    let arguments = Value::Object(arguments);
    match tool {
        Tool::Discover => {
            let _: DiscoverArgs = decode(tool, arguments)?;
            settled(client.discover())
        }
        Tool::Manifest => {
            let a: ManifestArgs = decode(tool, arguments)?;
            settled(client.manifest(&a.device))
        }
        Tool::Read => {
            let a: ReadArgs = decode(tool, arguments)?;
            settled(
                client
                    .read(&a.device, &a.channel)
                    .map(|sample| SampleJson::from(&sample)),
            )
        }
        Tool::Write => {
            let a: WriteArgs = decode(tool, arguments)?;
            settled(
                client
                    .write(&a.device, &a.channel, a.value)
                    .map(|sample| SampleJson::from(&sample)),
            )
        }
        Tool::RunProgram => {
            let a: RunProgramArgs = decode(tool, arguments)?;
            let steps = a
                .steps
                .into_iter()
                .map(|step| Command {
                    device: step.device,
                    channel: step.channel,
                    value: step.value,
                })
                .collect();
            settled(client.run_program(steps))
        }
        Tool::Abort => {
            let a: AbortArgs = decode(tool, arguments)?;
            settled(client.abort(&a.device, &a.reason))
        }
        Tool::Grant => {
            let a: GrantArgs = decode(tool, arguments)?;
            settled(client.hold_grant(&a.device, &a.channel))
        }
        Tool::ReleaseGrant => {
            let a: GrantArgs = decode(tool, arguments)?;
            settled(client.release_grant(&a.device, &a.channel))
        }
        Tool::Preflight => {
            let a: PreflightArgs = decode(tool, arguments)?;
            settled(client.preflight(&a.device, &a.channel, a.value))
        }
        Tool::Poll => {
            let a: PollArgs = decode(tool, arguments)?;
            settled(client.poll(a.dt))
        }
    }
}

/// Shape a device call's answer. A device error is a *result* the agent
/// must read — `isError: true`, the error as `{kind, message}` — not a
/// JSON-RPC error: the call was well-formed, the device said no, and the
/// agent's next move depends on why. An encoding failure, by contrast, is
/// the server's fault and is reported as one.
fn settled<T: Serialize>(outcome: MhsResult<T>) -> Result<ToolOutcome, RpcError> {
    match outcome {
        Ok(value) => match compact(&value) {
            Ok(text) => Ok(ToolOutcome::ok(text)),
            Err(e) => Err(RpcError::new(INTERNAL_ERROR, e.to_string())),
        },
        Err(error) => Ok(ToolOutcome::error(&error)),
    }
}
