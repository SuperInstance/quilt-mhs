# Security policy

## What this software is — and is not

`quilt-mhs` is an adapter between the quilt ecosystem and Anthropic's
Model Hardware Standard (MHS). The standard was announced on 2026-08-27 as
a research preview and has **no public specification or SDK yet**
([MHS-SPEC-WATCH.md](MHS-SPEC-WATCH.md)). Everything here runs against
simulated devices — the built-in mock lab, or devices described by JSON
files — in one process or over a local pipe between processes; no real
hardware is driven and nothing listens on a network. The safety behavior
below is real and tested, but it is our reading of an announcement, not
a conformance claim against a published standard.

## Threat model, in plain language

The trust boundary is the **device**. An AI agent — or any other caller of
`MhsClient` — is untrusted: it may send values that are out of range, of
the wrong shape, not numbers at all, or writes to channels it has no
business touching. The device checks every write against the envelope its
manifest declares and rejects what it does not allow. The controller
(`QuiltMhsAdapter`) never pre-validates and never second-guesses a
rejection; "being polite" is not a safety mechanism.

The same holds for every surface added in 0.2 — the wire protocol
(`mhs::wire`), the MCP server (`mcp`) and the `quilt-mhs` CLI. Each of
them is a transport in front of a device and adds no enforcement of its
own: a call through any of them returns exactly what the same call on the
device behind it returns, error variant and payload included. A harness
or a shell is not trusted to enforce anything, and does not try to.

A second, weaker boundary is the **transport**: a buggy implementation
could clamp instead of rejecting, or accept writes after an abort. The
conformance suite (`mhs::conformance`) exists to catch that, and includes
a test that a deliberately lying transport fails it. The suite reports the
same result, check for check, when it is run directly, over the wire and
through MCP.

## Guarantees

**A rejected write leaves the device unchanged.** Every write is checked
in a fixed order — latched, channel exists, channel writable, value sane,
range/limit/write-rate, interlock grant — before anything is stored
([docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)). The first failed check
decides the error: `Aborted`, `Unknown`, `BadValue`, `SafetyViolation` or
`GrantRequired`. Values of the wrong shape and non-finite numbers (NaN,
±∞) are refused before any range check, because a range check only sees
numbers. Every clock refuses a non-finite step.

**Abort latches, and only an operator unlatches.** After
`MhsClient::abort`, the device refuses every write until someone calls
`clear_abort` (`MockMHS::clear_abort` or `QuiltDeviceProfile::clear_abort`).
That method is deliberately **not** on the `MhsClient` trait, so an agent
working through the trait cannot clear its own abort. An agent *can*
cause an abort — by calling `abort`, by sending a program with a rejected
step on `MockMHS` or over a `FederationLink`, or by a controller
forgetting the last grant holder on a device — which is the safe
direction. On abort, **every** writable channel is parked at its park
value (assumption A-9): zero when the channel's bound contains zero — a
joint rests at 0°, it is not commanded to its negative limit — otherwise
that bound's floor, where the bound is the declared `range` or, for a
channel with no range, the limit `channel_limits` enforces; a `bool` or
`text` channel parks at the value its manifest declares. The value the
stop leaves is one the envelope would have accepted from a command, so an
estop cannot park a mechanism somewhere a write could not go. An abort
also drops every grant on the device, and a grant
cannot be taken while the device is latched (A-13): interlocks are
re-earned after an operator clears the latch, never inherited through it.

**Grants are explicit, shared, and torn down by FORGET.** A channel marked
`destructive: true` cannot be written unless a grant is held for it
(assumption A-7). Grants are acquired with `hold_grant`, released with
`release_grant`, and do not expire. At the controller, several cells may
hold one grant; the holders are visible through
`QuiltMhsAdapter::interlocks()`, each is released independently by
`forget`, and forgetting the last holder aborts the device before the
adapter drops its record of the grant (assumption A-10 — our policy, not
MHS's). At the transport a grant is simply held or not held per
`(device, channel)`; the transport does not track holders, and a grant on
a channel that is not destructive has no effect.

**Grant teardown is end to end.** When the controller forgets the last
holder of a grant, it calls `release_grant` on the transport *before* it
aborts the device, and the abort drops every other grant on that device
at the transport too; the controller's `interlocks()` view is updated to
match. A transport error during that teardown leaves the grant records
intact so the FORGET can be retried. `clear_abort` is a full operator
reset of the interlocks on both `MockMHS` and `QuiltDeviceProfile`.

**Fault injection exists, is off by default, and has no agent-facing
switch (A-15).** `MhsClient::disturb` sets a channel *without* asking the
envelope, because physics does not ask permission — a lock breaks, a door
blows open. It is for simulators and operator consoles only; the default
implementation answers "unsupported", and a transport facing real
hardware must not implement it. Nothing an agent can reach offers it: the
MCP server has no `mhs_disturb` tool and no setting that creates one; a
wire server built with `WireServer::new` answers `disturb` with
`forbidden`, and only `WireServer::with_faults` — which the CLI exposes
as `serve --allow-faults` — forwards it. A disturbance is recorded in the
audit log under its own name, so the world's doing is never mistaken for
the agent's.

**The MCP server's only surface is its tools (A-17).**
`quilt_mhs::mcp::McpServer` speaks JSON-RPC 2.0 over stdio and offers ten
tools — discover, manifest, read, write, run a program, abort, hold and
release a grant, preflight, poll — each with a schema generated from the
Rust type its arguments are decoded into, so what the agent is shown
cannot drift from what the server accepts. A write the device refused
comes back as a tool result with `isError: true` and the error's kind,
not as a protocol error, so the agent learns *why* it was refused. The
device behind the server still enforces everything above; `mhs_abort` is
final for an agent, because no tool clears the latch. There is no
authentication: the transport is a local subprocess reading its stdin, and
**anyone who can start the process, or write to its stdin, can command
everything it serves.** It is meant for a harness you run yourself, not
for a socket.

**The audit log proves the log is intact; it cannot prove it is *the*
log.** `AuditLog<C>` (feature `audit`) wraps any transport and records
every call that crosses it — fault injection and preflight included — in
a SHA-256 hash chain. `verify()` proves, for the records present:
**content integrity** (every field of a record is as it was written) and
**order and completeness within the log** (a record removed from the
middle, reordered or inserted breaks the chain or the numbering, and a
log whose first record is not record 1 has lost its beginning). It does
**not** prove:

- **who issued a command.** Nothing authenticates anyone; the log records
  what crossed the transport, not who was driving.
- **that the tail is intact.** Removing records from the end leaves a
  shorter chain that verifies. Pin the head — `head()`, the hash of the
  last record — somewhere the log cannot reach, and check with
  `verify_against(pinned_head)`.
- **that the log was not replaced wholesale.** Anyone who can write the
  log file can replace it with a new chain that is perfectly consistent.
- **the time, against the world's clock** — only that the host clock never
  stepped backwards between two records — **or anything about a call that
  did not return.** Calls made through `inner_mut()` are not recorded.

**Preflight is advice; the write is the decision (A-18).**
`MhsClient::preflight` answers "would this value be accepted?" without
touching the device. The default answer comes from the published manifest
alone and cannot see the latch, the write-rate window or held grants; the
mock lab answers with its real envelope, latch and rate window included.
Either way it is a prediction, not a permission: state can change between
the question and the write, and the device checks the write again in
full.

**The code is safe Rust.** `#![forbid(unsafe_code)]` is enforced at the
library crate root; the CLI crate contains no `unsafe` but does not
carry the lint. The library's direct dependencies are `serde`,
`serde_json` and `schemars`, plus `sha2` behind the `audit` feature; the
CLI crate adds `clap`. New dependencies require a discussion first
([CONTRIBUTING.md](CONTRIBUTING.md)).

## The command-line interface

`quilt-mhs` (crate `quilt-mhs-cli`) is the wire protocol and the MCP
server in a binary. It adds no enforcement of its own, and three of its
options need to be understood before it is pointed at anything:

- **`--allow-faults`** (on `serve` only) makes the server answer `disturb`
  requests, which bypass the device's envelope (A-15). It is for
  simulators and operator consoles. **It must never be used with real
  hardware, and never on a server an agent can reach.** `mcp` has no such
  option and never exposes fault injection.
- **`--wire <command>...`** runs the command you name as a child process,
  with no shell, and trusts what it answers as if it were the device.
  Only point it at a server you trust. Before this process SERVES such a
  transport (`serve`, `mcp`) it checks every device it names against
  `validate()` and refuses to start if one publishes an invalid manifest;
  that proves the manifest is consistent, not that the device keeps it.
  The check is a **startup snapshot** taken once per served transport: a
  transport that changes its manifest after `serve` or `mcp` accepted it
  keeps being served without re-validation, and every later call goes
  against whatever it publishes now. Nothing in this process polices a
  running transport, and this crate cannot make the far side honest — it
  checks consistency, not honesty.
  One-shot commands do not pay that round trip and do not get that check.
- **`serve` and `mcp` have no authentication, and no caller attribution.**
  They read requests from stdin until it closes; anyone who can write to
  that stdin commands the lab. That includes the interlock: `mhs_grant` is
  a tool like any other, so an agent on that stdin can grant itself a
  destructive channel and then write it — the device enforces the grant
  requirement, and nothing enforces who took the grant. The controls that
  do hold are the process boundary (who can reach that stdin) and the
  operator-side surfaces the agent never gets (`clear_abort`, `disturb`).
  They are for a local subprocess, not a network socket.

Every command builds its transport afresh, so nothing carries over from
one command to the next: a grant taken by `grant` is gone before the next
command runs. `conformance` aborts a device and writes a destructive
channel under a grant; run it against a simulator or a bench device,
never a production machine.

## Scope limits — read these before relying on any of the above

- **Pre-spec.** Every MHS-specific behavior is tagged as an assumption
  (`A-n`) in `MHS-SPEC-WATCH.md`. The real specification may define
  different abort, grant or envelope semantics; the day it ships, the
  adapter is re-checked against it, not assumed compatible.
- **Not a certified safety function.** Nothing here has been assessed
  against a machinery-safety standard. The simulated devices model
  physics with a first-order lag; no real hardware is driven.
- **EU Machinery Regulation.** Regulation (EU) 2023/1230 applies from
  2027-01-20 and covers AI-based safety functions; an MHS file that
  constrains a machine may count as a regulated safety component
  ([MHS-SPEC-WATCH.md](MHS-SPEC-WATCH.md), fact F19). A real deployment
  needs a real risk assessment. Treat any
  `schemas/mhs-safety-envelope.schema.json` artifact you ship as
  potentially conformity-relevant.
- **Single writer, synchronous.** The core is synchronous and federation
  is in-process behind a mutex. Concurrent writers, a read racing a
  write, and a write landing after an abort (TOCTOU) are **not modeled**.
  The wire protocol and the MCP server are no wider than this: they
  answer one request at a time, never pipeline responses, and refuse a
  line longer than `MAX_LINE_BYTES`. Ordering and lease semantics for
  concurrent writers get decided when a real transport lands, and pinned
  by a new conformance check.
- **No authentication or authorization, and no network.** "Operator"
  means "code holding the device handle": anyone with a `MockMHS` or
  `QuiltDeviceProfile` value can call `clear_abort`. `SheetRuntime` is
  public, so in-process code can set a cell directly; the envelope guards
  the MHS seam, not operator code. The wire protocol and MCP server cross
  a process boundary over stdio, and nothing on that boundary is
  encrypted or authenticated — trust comes from controlling which
  processes can start the server and write to its stdin, not from the
  protocol. There is no network transport; putting one in front of
  `serve` or `mcp` (a socket, `ssh`, a proxy) is a deployment decision
  this code neither makes nor protects.
- **The audit log is tamper-evident, not tamper-proof.** It is kept in
  memory and written with `to_jsonl()`; whoever holds the file can
  replace it. A chain proves a log is intact; only a head pinned
  elsewhere proves it is the whole log.
- **Partial application of programs.** A rejected step stops a program
  and the receipt reports how many steps were accepted, but accepted
  steps stay applied. The mock lab (`Lab`, which `MockMHS` aliases),
  `FederationLink` and `QuiltDeviceProfile::run_program` then latch the
  device.

## Reporting a vulnerability

Please do not open a public issue for a security problem.

- If private vulnerability reporting is enabled on this repository, use
  it: the repository's **Security** tab → **Report a vulnerability**.
- Otherwise, contact the maintainer through their GitHub profile.

Include the affected file or behavior, a minimal reproduction (a test is
ideal), and what you observed versus what you expected.
