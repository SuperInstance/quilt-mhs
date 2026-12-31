# Architecture

This document explains how `quilt-mhs` is put together: which parts exist
today, which are planned, and where the seams are. It describes the code
on the `runnable-lab` branch; [docs/RUNNABLE-LAB-PLAN.md](RUNNABLE-LAB-PLAN.md)
is the roadmap for everything marked *planned*.

## The picture

Every box and edge below ships on this branch. (The same diagram is
embedded in the repository's `README.md`; keep the two in sync.)

```mermaid
flowchart TB
    Q["QuiltMhsAdapter<br/>(controller side)<br/>BIND · LINK · EFFECT · VIEW · TICK<br/>+ FORGET"]
    PORT1(["PORT 1 — MhsClient trait<br/>discover · manifest · read · write<br/>run_program · abort<br/>+ hold_grant / release_grant / poll / disturb / preflight defaults"])
    PORT2["PORT 2 — QuiltDeviceProfile<br/>(substrate side)<br/>sheet cells become channels<br/>cell contracts become the envelope"]
    FL["FederationLink / FederationPair<br/>two quilt runtimes driving each other<br/>(in-process)"]
    M["MockMHS<br/>six in-memory lab devices<br/>the reference envelope"]
    W["WireClient / WireServer<br/>mhs::wire<br/>newline-delimited JSON"]
    SD["SimDevice · Lab · load_device<br/>mhs::sim · mhs::file"]
    AUD["AuditLog<br/>quilt_mhs::audit (feature: audit)"]
    MCP["MCP server<br/>JSON-RPC 2.0 over stdio"]
    CLI["quilt-mhs CLI"]
    CONF["mhs::conformance<br/>C1..C17, run against any MhsClient"]

    Q -->|drives devices through| PORT1
    M -->|implements| PORT1
    PORT2 -->|implements, over itself| PORT1
    FL -->|implements| PORT1
    FL -->|holds a share of| PORT2
    W -->|implements| PORT1
    SD -->|implements| PORT1
    CONF -->|probes every implementation| PORT1
    AUD -->|wraps any| PORT1
    MCP -->|serves any| PORT1
    CLI -->|selects a| PORT1
```

Three things to notice:

- **Everything that can vary sits behind one trait.** The controller
  (`QuiltMhsAdapter`) knows only `MhsClient` and the types in
  `mhs::types`. `MockMHS` (a `Lab`), `QuiltDeviceProfile` and
  `FederationLink` are three implementations of that one trait;
  `WireClient` and `SimDevice`/`Lab` (with devices loaded from JSON by
  `load_device`) are two more, and `AuditLog`, the MCP server and the CLI
  are wrappers around and consumers of any of them.
- **PORT 2 is PORT 1 turned around.** A `QuiltDeviceProfile` *serves* a
  quilt sheet as an MHS device and, at the same time, *implements*
  `MhsClient` over itself. That is what makes the intra-quilt loop free:
  an adapter can drive a sheet with no plumbing at all.
- **Federation is two controllers crossed.** `FederationPair::demo()`
  builds two sheets (`quilt-A`, `quilt-B`), two `FederationLink`s and two
  adapters; adapter `a` holds the link to sheet B and adapter `b` the link
  to sheet A. Each runtime sees the other only as an MHS device. The link
  is in-process today (`Arc<Mutex<QuiltDeviceProfile>>`); a real transport
  replaces the body of its methods and nothing else.

## The two seams

PORTING.md names two seams, not one. They change for different reasons and
on different days.

**The behavioral seam is `MhsClient`** (`crates/quilt-mhs/src/mhs/client.rs`).
It is what the quilt controller needs from *any* MHS-shaped system:
discover devices, fetch a manifest, read, write, run a program, abort —
six required methods — plus five provided methods a simple transport may
leave at their defaults (`hold_grant`, `release_grant`, `poll`, `disturb`,
`preflight`). It is deliberately
synchronous: the quilt core is sync and asynchrony happens at the
boundary. A new transport is one new `impl MhsClient` and nothing else in
the crate changes. The conformance suite is how you know the new
implementation is honest.

**The vocabulary seam is `mhs::types`**
(`crates/quilt-mhs/src/mhs/types.rs`). It is the words the seam speaks:
`DeviceManifest` (the announcement's "reference file"), `Channel` and its
`ChannelKind`, `SafetyEnvelope`, `MhsValue`, `Sample`, `Command`, the
receipts and `MhsError`. Every field there is either named in press
coverage or carries an `A-n` assumption tag from
[MHS-SPEC-WATCH.md](../MHS-SPEC-WATCH.md). When the real specification
ships, its own manifest and command types are reconciled *here* (newtype
wrappers, field renames) and `cargo run --bin gen-schemas` regenerates
`schemas/`.

Why two: a transport can behave perfectly and still use the wrong words.
The diff-day procedure in PORTING.md therefore plans for exactly two files
to change — the new `MhsClient` implementation and `mhs/types.rs` — and
nothing else. `QuiltDeviceProfile` is the mirror image of the same
vocabulary: it *produces* a manifest rather than consuming one.

## The envelope check order

Every write crossing `MhsClient::write` is checked **by the device**, never
by the agent and never by the adapter. The reference implementation is
`SimDevice::enforce` (`mhs/sim.rs`); `QuiltDeviceProfile::write` follows
the same order, with the two deviations noted at the end of this section.
The checks run in a fixed sequence and the first failure wins:

| # | Question | Error if not |
|---|---|---|
| 1 | Is the device latched after an abort? | `MhsError::Aborted` |
| 2 | Does the channel exist? | `MhsError::Unknown` |
| 3 | Is the channel writable? | `MhsError::Unknown` (mock); `MhsError::BadValue` on a quilt sheet, where the cell exists but is not an IO cell |
| 4 | Is the value sane — a finite number, and of the channel's `ChannelKind`? | `MhsError::BadValue` |
| 5 | Is the value inside the declared range, the enforced channel limit, and the write-rate limit? | `MhsError::SafetyViolation` |
| 6 | Is the channel destructive with no interlock grant held? | `MhsError::GrantRequired` |

(The doc comment on `SimDevice::enforce`, repeated on `MhsClient`, numbers
this as five steps: the mock only searches its writable list, so for it
"exists" and "is writable" are one lookup. The quilt sheet separates them
because it knows the cell and still refuses the write.)

The order is the contract, and each position has a reason:

- **Latched first (1).** After an abort nothing on that device is
  writable, not even an in-range value to an ordinary channel. Checking
  the latch before anything else means no code path can mutate a parked
  device.
- **Channel before value (2–3).** A value cannot be judged without the
  channel it is meant for: the channel supplies the kind and the range.
- **Kind before range (4 before 5).** The range check only sees the
  numeric view of a value (`MhsValue::as_f64`), which is `None` for
  `Bool`, `Str` and `Null`. A range check alone therefore *skips* those
  values — that is exactly how `Str("hot")` once landed on
  `bath.setpoint`. Non-finite numbers are refused first for the same
  reason in reverse: `NaN` compares false against every bound and, once
  stored, never leaves.
- **Envelope before interlock (5 before 6).** An out-of-limit value is
  wrong no matter who is asking. Reporting `GrantRequired` for it sends
  the agent off to acquire a grant for a write that will be refused again
  — the wrong recovery path. `tests/devices.rs` pins this: an over-range
  write to the destructive `gripper.cmd` with no grant is a
  `SafetyViolation`.

A rejected write at any step leaves the device state unchanged. For a
program (`run_program`) the guarantee is per step, not per program: steps
that were already accepted stay applied and the receipt reports how many
(`accepted_steps`, `completed: false`). What happens next is the
transport's abort policy (assumption A-5): `MockMHS` latches every device
the program had touched — the devices of the steps that ran, including
the one whose step was refused; a later step's device is left alone — and
`FederationLink` latches the device whose step was rejected.

**The substrate side matches the mock.** `QuiltDeviceProfile::write`
applies the steps above in the same order (the contract range is checked
before the interlock), a rejected program step latches the sheet, abort
is first-out and parks IO cells at their park value, and no grant
survives a latch or an operator's clear.

## Value kinds

A channel declares the shape of value it accepts, `ChannelKind`, and a
value has one of five shapes, `MhsValue`. Step 4 above accepts a value
only when the shapes agree (`ChannelKind::accepts`):

| value \ channel kind | `Number` | `Bool` | `Text` | `Enum` |
|---|---|---|---|---|
| `Int(i64)` | accepted | refused | refused | accepted (index form) |
| `Float(f64)`, finite | accepted | refused | refused | refused |
| `Float(f64)`, NaN or ±∞ | refused | refused | refused | refused |
| `Bool(bool)` | refused | accepted | refused | refused |
| `Str(String)` | refused | refused | accepted | accepted (name form) |
| `Null` | refused | refused | refused | refused |

"Refused" is `MhsError::BadValue`; the sheet or device is unchanged. After
the kind check, the range and limit (step 5) apply to the numeric view of
the value, so an `Enum` written as an index is range-checked while one
written as a name is not — names are not validated against any list yet.

Where a channel's kind comes from:

- **Mock devices declare it** in `Channel { kind, .. }`. Every channel in
  the mock lab is a `Number` channel today: the manifests rely on the
  `kind` default, including channels whose `unit` says `bool` or `enum`
  (`door.lock`, `plate.holder`, `lock.state`). Those are written as
  numbers (`0`, `1`, `2`), not as `MhsValue::Bool`.
- **A quilt sheet infers it** from the cell's current value
  (`ChannelKind::of`): `Int`/`Float` → `Number`, `Bool` → `Bool`, `Str` →
  `Text`, `Null` → `Number`. `QuiltDeviceProfile::build_manifest` and
  `QuiltDeviceProfile::write` use the same inference, so the published
  manifest and the write check cannot disagree, and a cell's kind cannot
  drift through writes. The sheet never infers `Enum`.

## What runs today, what is planned

Everything in the first list runs with no hardware, no SDK and no network.
The second list is what the plan still has open.

**Ships on this branch**

- `QuiltMhsAdapter`: the 5+1 quilt opcodes (BIND / LINK / EFFECT / VIEW /
  TICK + FORGET) mapped onto `MhsClient`, with interlock grants as
  first-class, forgettable state and the laws pinned in `tests/laws.rs`.
- `MockMHS`: six devices (`mock-arm-01`, `mock-thermal-01`,
  `mock-incubator-01`, `mock-microscope-01`, `mock-plate-handler-01`,
  `mock-laser-01`) with first-order lag dynamics, the envelope in the
  order above, an append-only journal, an abort latch and park-value
  teardown (A-6, A-9), and a clock that refuses non-finite ticks. It is
  a `Lab` (`mhs::sim`), the reusable simulator; devices can also be
  loaded from JSON (`mhs::file`).
- `QuiltDeviceProfile` + `SheetRuntime`: a quilt sheet served as an MHS
  device (the demo sheet is a small boat controller), with kind safety,
  interlocks and abort. `FederationLink` / `FederationPair`: two sheets
  driving each other in-process.
- `mhs::wire`: the wire protocol, newline-delimited JSON over any
  `Read`/`Write` (`WireClient`, `WireServer`), so any language can be a
  transport or drive one (A-16).
- `mhs::scenario`: typed step files with expectations; the eight files in
  `examples/` run and pass.
- The `quilt-mhs` CLI (`crates/quilt-mhs-cli`) and the MCP server
  (`quilt_mhs::mcp`, A-17) over stdio, both built over `MhsClient` and
  adding no behaviour of their own; `MhsClient::preflight` (A-18); the
  hash-chained `AuditLog` (feature `audit`); operator-side fault
  injection (`disturb`, A-15), never exposed to an agent.
- `mhs::conformance`: the porting contract, identified on this branch as
  C1..C17. `MockMHS` and `QuiltDeviceProfile` pass it; a transport that
  clamps instead of rejecting fails C5. The module is the source of
  truth for which checks exist, which are assumption-tagged, and which
  may be skipped with a reason. The report is identical direct, over the
  wire, over MCP and through the audit log.
- Generated, drift-checked JSON schemas under `schemas/`.
- CI: rustfmt, clippy with warnings denied, tests on stable and the
  library on the MSRV (1.75; the CLI needs 1.85 because of `clap`),
  strict rustdoc. `#![forbid(unsafe_code)]`. Dependencies: `serde`,
  `serde_json`, `schemars`, `sha2` (behind `audit`); the CLI adds `clap`.

**Still planned — see [docs/RUNNABLE-LAB-PLAN.md](RUNNABLE-LAB-PLAN.md)**

- Round 4's remainder: a telemetry `History`. (There is no
  `DeviceBuilder` type; a device is built with `SimDevice::new(..)
  .with_lag(..)`, and the Rust examples for every surface are in
  `crates/quilt-mhs/examples/`.)
- The real MHS transport, the day the specification ships
  ([PORTING.md](../PORTING.md)).

## Reading the code

| Path | Responsibility |
|---|---|
| `crates/quilt-mhs/src/lib.rs` | Crate root: `#![forbid(unsafe_code)]`, module tree, the few re-exports (`QuiltMhsAdapter`, `QuiltDeviceProfile`, `SheetRuntime`, `MhsClient`, `MockMHS`). |
| `src/mhs/types.rs` | The vocabulary seam. `MhsValue`, `ChannelKind`, `Channel`, `SafetyEnvelope`, `DeviceManifest`, `Sample`, `Command`, `ProgramReceipt`, `AbortReceipt`, `MhsError`. |
| `src/mhs/client.rs` | PORT 1. The `MhsClient` trait: six required methods, five provided. |
| `src/mhs/sim.rs` | `SimDevice` (validated manifest, state, lag, `enforce` — the reference envelope check — `park`) and `Lab` (devices, grants, clock, journal; `tick` is the control-loop step, `clear_abort` and `disturb` are operator-side, off the trait on purpose). |
| `src/mhs/mock.rs` | The six mock devices' manifest and state constructors, and `Lab::new()` — `MockMHS` — which assembles them. |
| `src/mhs/file.rs` | `DeviceSpec`, `parse_device`, `load_device`, `load_lab`: devices from JSON, validated before anything is served. |
| `src/mhs/wire.rs` | The wire protocol: `WireServer`, `WireClient`, `WireError`. |
| `src/mhs/scenario.rs` | The scenario file format (`Scenario`, `Step`, `Expect`) and the runner (`run`, `run_file`). |
| `src/mcp/` | The MCP server (`McpServer`), its ten tools (`tools`), and `McpClient` over a `StdioTransport`. |
| `src/audit/mod.rs` | `AuditLog`: the SHA-256 hash chain, `verify`, `verify_against`, `to_jsonl` / `from_jsonl`. |
| `crates/quilt-mhs-cli/` | The `quilt-mhs` binary: `cli.rs` (the command surface), `transport.rs` (the transport flags), `program.rs` (code files), `main.rs`. |
| `src/mhs/conformance.rs` | `run_conformance`, `core_passes`, `CheckResult`. The contract every transport must pass. |
| `src/controller/mod.rs` | `QuiltMhsAdapter`: cells, links, hands, device bindings, interlock grants, FORGET teardown, the opcode journal. |
| `src/device/mod.rs` | PORT 2. `SheetCell`, `SheetCellKind`, `SheetRuntime`, `QuiltDeviceProfile` and its `MhsClient` impl. |
| `src/device/federation.rs` | `FederationLink` (an `MhsClient` over a shared remote profile), `FederationPair`, `PairSide`. |
| `src/bin/gen_schemas.rs` | Regenerates `schemas/` from the Rust types. `tests/schemas.rs` fails on drift. |
| `tests/laws.rs` | The 5+1+1 laws through the adapter over `MockMHS`. |
| `tests/conformance.rs` | `MockMHS` and `QuiltDeviceProfile` pass the suite; a clamping transport fails C5. |
| `tests/devices.rs`, `tests/federation.rs` | Per-device manifests and dynamics; the envelope order, kind safety and non-finite tick refusal; inter-quilt operation end to end. |
| `tests/schemas.rs`, `schemas/`, `examples/` | Schema drift, round-trips and the `examples/*.json` files; the generated JSON schemas; the eight runnable scenarios, two JSON devices and the Python reference client. |
| `tests/sim.rs`, `tests/file_device.rs`, `tests/scenarios.rs` | The simulator's refusals and dynamics; JSON device files and every way a file can be wrong; the eight examples run to their last step. |
| `tests/wire.rs`, `tests/mcp.rs`, `tests/audit.rs` | The wire protocol, MCP and the audit log, each proven three ways: differentially (the conformance report is identical to the direct one), by error round trip, and by abuse. |
| `tests/fault_injection.rs`, `tests/preflight.rs` | `disturb` through the trait; what preflight sees and that it touches nothing. |
| `tests/red_team.rs`, `tests/red_team_surfaces.rs`, `tests/red_team_agent.rs` | Adversarial probes through the public API only, against the core, the lab substrate and the agent-facing surfaces; the tests that found defects now pin the fixes. |
| `crates/quilt-mhs/examples/` | A runnable Rust example per surface (`cargo run -p quilt-mhs --example <name>`); see its `README.md`. |
| `tests/api_surface.rs` | The Round-1 API as a downstream crate sees it: manifest validation, `MhsValue` ↔ plain JSON, `MhsError` conversions and `Debug` output. |
