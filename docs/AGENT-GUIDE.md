# Agent Guide — driving a lab through MCP

**Audience:** the author of an agent harness, or anyone configuring an MCP
client to operate devices through quilt-mhs. By the end you will know what
the server is, which tools it offers, what each refusal means and what an
agent must do about it, and how to run a whole session without speaking
MCP at all. The CLI is documented separately in [CLI.md](CLI.md); the
safety reasoning is in [ARCHITECTURE.md](ARCHITECTURE.md) and
[SECURITY.md](../SECURITY.md).

Everything here runs against the **simulated lab** — six mock devices, no
hardware, no SDK. The devices are simulated; the enforcement is not. Every
refusal below is the device's own answer, and the same code path will
answer the day a real transport sits behind the server.

## What MCP is, in one paragraph

The Model Context Protocol is a JSON-RPC 2.0 convention for exposing
capabilities to an agent harness as *tools*: the harness lists the tools,
puts their names and argument schemas in the model's context, calls one
with arguments the model produced, and hands the model its result. A tool
result is data, not an error: it can say "no" and explain why, and the
model's next move depends on the reason. quilt-mhs serves an MHS transport
as ten such tools over stdio (assumption A-17 in
[MHS-SPEC-WATCH.md](../MHS-SPEC-WATCH.md): the tool names and shapes are
ours; the real SDK will name its own).

## The server

The binary is an MCP server. Build it once and start it with `mcp`:

```bash
cargo build -p quilt-mhs-cli
./target/debug/quilt-mhs mcp
```

It reads JSON-RPC from stdin, writes to stdout, writes nothing else to
stdout, and stops at end of input. The transport flags select what it
serves, before or after the command: none or `--mock` for the six-device
lab; `--device <file>…` for the devices JSON files describe; `--wire
<command>…` for a wire-protocol server run as a subprocess.

```bash
./target/debug/quilt-mhs mcp --device examples/devices/thermal-bath.json
```

From Rust, the same server over any `MhsClient` — the mock lab, a device
loaded from a file, an audit-logged transport, tomorrow the real SDK:

```rust
use quilt_mhs::mcp::McpServer;
use quilt_mhs::MockMHS;
use std::io;

fn main() -> io::Result<()> {
    let mut server = McpServer::new(MockMHS::new()); // any MhsClient
    server.serve(io::stdin().lock(), io::stdout().lock())
}
```

Framing is UTF-8, one JSON object per line. The handshake is
`initialize` (answered with the protocol version, the capabilities
`{"tools": {"listChanged": false}}` and `serverInfo`), the
`notifications/initialized` notification, then `tools/list` and
`tools/call`. The server keeps no session and no method requires
`initialize` first; `ping` answers `{}`; any other method is `-32601`. A
request without an `id` is a notification: acted on when it can be, never
answered — not even with an error. If you need to know what happened, send
a request.

## The ten tools

Every argument object is closed (`additionalProperties: false`): a
misspelled argument is an error, never a silently ignored setting. A
`value` is always a plain JSON scalar — a number, a string, a boolean or
`null` — never an array, an object, or a tagged form such as
`{"Float": 65.0}`. `65` is an integer and `65.0` a float, and each is
written as sent.

| Tool | Arguments | Result (the `text` of the content) | Note |
|---|---|---|---|
| `mhs_discover` | `{}` | a JSON array of device ids | reading only; call it first |
| `mhs_manifest` | `{device}` | the device's manifest as JSON: `device_id`, `model`, `firmware`, `tags`, `readable[]`, `writable[]`, `safety`, `transport` | reading only; each channel carries `name`, `unit`, `writable`, `range`, `destructive`, `kind` |
| `mhs_read` | `{device, channel}` | `{"device", "channel", "value", "t"}` | pure: changes nothing, never advances `t` |
| `mhs_write` | `{device, channel, value}` | a sample, as `mhs_read` | the device enforces its envelope; a refusal is `isError: true` |
| `mhs_run_program` | `{steps: [{device, channel, value}…]}` | `{"accepted_steps", "completed", "abort_reason"}` | all-or-abort; an empty program completes |
| `mhs_abort` | `{device, reason}` | `{"device", "reason", "latched"}` | `reason` is required and must not be blank; final for an agent |
| `mhs_grant` | `{device, channel}` | `null` | the interlock for a destructive channel |
| `mhs_release_grant` | `{device, channel}` | `null` | idempotent |
| `mhs_preflight` | `{device, channel, value}` | `{"accepted", "violations", "requires_grant"}` | a prediction, not a permission |
| `mhs_poll` | `{dt}` | the device clock after the step | for simulated transports, whose devices only move when time is stepped |

`mhs_poll` exists because the lab's devices only move when time is
stepped: a setpoint written to the bath is visible at once, but the bath
temperature follows it only when the clock advances (it relaxes with a
20-second time constant). `dt` must be a finite number greater than zero;
anything else is refused with `not_monotonic` and the clock stays where it
was. The strings `"nan"`, `"inf"` and `"-inf"` are also accepted and are
always refused, so that a harness can prove a non-finite tick never
reaches a device clock (conformance C17).

## Refusals, and what an agent must do

A well-formed call the device refused is **not** a JSON-RPC error. It is a
tool result with `isError: true`, and its text is the JSON of
`{"kind": "<snake_case>", "message": "<what happened>"}`. `kind` is one of
`unknown`, `safety_violation`, `grant_required`, `aborted`, `bad_value`,
`not_monotonic`, `transport` — the same strings the wire protocol and the
CLI use. Three of them are the ones an agent gets wrong most often, and
for each the rule is the same: **do not send the same write again; it
will be refused again.**

| `kind` | What it means | What the agent does |
|---|---|---|
| `safety_violation` | the value is outside the channel's range, its enforced limit, or its write rate; the device is unchanged | **Do not retry, and do not clamp and retry on your own initiative.** Report the refusal with the limit the message names, or propose a value the manifest allows. |
| `grant_required` | the channel is `destructive` and no interlock grant is held | **Take a grant only with an operator's approval** — which is advice to you, not something the server can check: it cannot tell who is asking, so the process boundary in front of it is the real control (SECURITY.md). Then `mhs_grant {device, channel}`, the write, and `mhs_release_grant` as soon as the action is done. Never hold a grant "just in case". |
| `aborted` | the device is latched after an abort (or after a program that tripped the envelope) and refuses everything until an operator clears it | **Stop.** No tool clears a latch; a human decides when the machine may be driven again. Reads still work, so the agent can report the state. |

The other kinds are caller or transport faults, fixed by changing the
call: `bad_value` (the value has the wrong shape for the channel's `kind`,
or is not a value at all — the manifest says what the channel accepts),
`unknown` (no such device or channel — re-read the manifest), and
`transport` (the transport failed or does not support the call; this one
*may* be transient).

A malformed request *is* a JSON-RPC error, for the harness: `-32700`
(not JSON), `-32600` (not a request), `-32601` (unknown method),
`-32602` (unknown tool, or an argument that is missing, extra or of the
wrong shape — checked before the device is called), `-32603` (the server
failed). An unknown tool's message lists the tools that exist.

## The preflight loop

Before a write an agent cannot undo — anything on a destructive channel,
anything expensive or slow — ask first, then write, then read back:

1. `mhs_preflight {device, channel, value}` — would this be accepted?
2. If `accepted` is false, read `violations`, fix the value, and ask
   again; if `requires_grant` is true, agree the grant with an operator
   and take it with `mhs_grant`.
3. `mhs_write {device, channel, value}` — the device decides.
4. `mhs_read {device, channel}` — the value that actually landed.

What preflight can see depends on the transport behind the server. The
mock lab and devices loaded from JSON run their real envelope check, so
they see the latch (a latched device answers `aborted`, as an error) and
the write-rate window (a preflight right after a write on a rate-limited
channel reports the rate violation), and they report the first reason
the device would give. A transport reached over the wire answers from the
published manifest alone — kind, range and limit — and cannot see the
latch, the rate window or held grants, which is why `requires_grant` is
a requirement rather than a verdict. Either way, `mhs_write` checks the
envelope again: preflight is a prediction, never a permission.

## A worked session

Every line below is what a fresh `quilt-mhs mcp` answers; the harness
sends the first line of each pair, the server the second. The bath
(`mock-thermal-01`) has a writable `bath.setpoint` in 0..100 °C and a
readable `bath.temperature` that follows it with a 20 s time constant.

The handshake:

```text
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"agent-guide","version":"0"}}}
{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"quilt-mhs","version":"0.2.0"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
```

Discover, then read the manifest before touching anything (elided here;
it is the same JSON `quilt-mhs manifest mock-thermal-01` prints):

```text
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"mhs_discover","arguments":{}}}
{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"[\"mock-arm-01\",\"mock-incubator-01\",\"mock-laser-01\",\"mock-microscope-01\",\"mock-plate-handler-01\",\"mock-thermal-01\"]"}],"isError":false}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mhs_manifest","arguments":{"device":"mock-thermal-01"}}}
{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"{\"device_id\":\"mock-thermal-01\", … \"safety\":{\"channel_limits\":{\"bath.setpoint\":[0.0,100.0],\"pump.duty\":[0.0,100.0]}, …}"}],"isError":false}}
```

Preflight a value the envelope refuses, then one it accepts:

```text
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"mhs_preflight","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint","value":150}}}
{"jsonrpc":"2.0","id":4,"result":{"content":[{"type":"text","text":"{\"accepted\":false,\"violations\":[\"value Int(150) outside declared range (0.0, 100.0)\"],\"requires_grant\":false}"}],"isError":false}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"mhs_preflight","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint","value":65}}}
{"jsonrpc":"2.0","id":5,"result":{"content":[{"type":"text","text":"{\"accepted\":true,\"violations\":[],\"requires_grant\":false}"}],"isError":false}}
```

Write it, step the clock, read the bath back:

```text
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"mhs_write","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint","value":65}}}
{"jsonrpc":"2.0","id":6,"result":{"content":[{"type":"text","text":"{\"device\":\"mock-thermal-01\",\"channel\":\"bath.setpoint\",\"value\":65,\"t\":0.0}"}],"isError":false}}
{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"mhs_poll","arguments":{"dt":30}}}
{"jsonrpc":"2.0","id":7,"result":{"content":[{"type":"text","text":"30.0"}],"isError":false}}
{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":"mock-thermal-01","channel":"bath.temperature"}}}
{"jsonrpc":"2.0","id":8,"result":{"content":[{"type":"text","text":"{\"device\":\"mock-thermal-01\",\"channel\":\"bath.temperature\",\"value\":55.40540311361752,\"t\":30.0}"}],"isError":false}}
```

Abort when the run is over — with a reason the operator will read — and
see what the latch means: a read still works and shows the setpoint
parked at 0 (its park value: zero is inside 0..100), a write is refused:

```text
{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mhs_abort","arguments":{"device":"mock-thermal-01","reason":"run complete: bath held at 65 for 30 s"}}}
{"jsonrpc":"2.0","id":9,"result":{"content":[{"type":"text","text":"{\"device\":\"mock-thermal-01\",\"reason\":\"run complete: bath held at 65 for 30 s\",\"latched\":true}"}],"isError":false}}
{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"mhs_read","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint"}}}
{"jsonrpc":"2.0","id":10,"result":{"content":[{"type":"text","text":"{\"device\":\"mock-thermal-01\",\"channel\":\"bath.setpoint\",\"value\":0.0,\"t\":30.0}"}],"isError":false}}
{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"mhs_write","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint","value":65}}}
{"jsonrpc":"2.0","id":11,"result":{"content":[{"type":"text","text":"{\"kind\":\"aborted\",\"message\":\"device latched after abort: run complete: bath held at 65 for 30 s\"}"}],"isError":true}}
```

From then on the agent can read and report, and nothing else, until an
operator clears the latch from outside the server (`Lab::clear_abort` on
the transport the server holds).

## There is no fault-injection tool, and there never will be

Fault injection (`disturb`, assumption A-15) sets a channel without asking
the envelope, because physics does not ask permission: a lock breaks, a
door blows open. An agent that could call it could step around every
limit a device enforces. The MCP server has no setting that switches it
on; `tools/call` for `mhs_disturb` is `-32602`, an unknown tool. The
scenario runner (`quilt-mhs run`) and a wire server started with
`serve --allow-faults` can inject faults, for operators and simulators
only — never hand an agent a server started that way. The same rule
applies to a harness you write: do not add a tool of your own that calls
`MhsClient::disturb`.

## The wire protocol instead of MCP

A harness that cannot speak MCP — a test runner, a script, a driver in
another language — can speak the wire protocol instead. It is the same
transport with less ceremony: newline-delimited JSON requests and
responses over any pair of byte streams, with the same methods as the
trait (`discover`, `manifest`, `read`, `write`, `run_program`, `abort`,
`hold_grant`, `release_grant`, `poll`, and `disturb` on a server that
allows faults), the same plain-scalar values, and errors whose `kind`
uses the same seven spellings. Start it with `quilt-mhs serve` and use
the Python reference client in `examples/python/mhs.py`, or read the
protocol's normative text — every method, parameter, error and example
line — in the module doc of `quilt_mhs::mhs::wire`
(`crates/quilt-mhs/src/mhs/wire.rs`). One difference to know: the wire
has no `preflight` method, so a preflight asked over the wire is answered
from the manifest (the trait's default) rather than by the lab.
