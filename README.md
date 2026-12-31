# quilt-mhs — the quilt ecosystem × Anthropic's Model Hardware Standard

> **A quilt cell is an addressable resource. An MHS device is an addressable
> resource. This repo is the two adapters that make those the same sentence.**

<p align="center">
  <img src="docs/images/hero.jpg" width="680" alt="Two warm systems — a patchwork of fabric cells and a shelf of brass lab instruments — joined by a single amber-lit bridge where they meet">
</p>

Anthropic announced the **Model Hardware Standard (MHS)** on 2026-08-27: a
shared specification for AI agents to safely operate physical devices —
microscopes, liquid handlers, robotic arms — "USB-C" style ([CNBC,
2026-08-27][cnbc]). The specification and SDK are **not public yet**
(research preview; open source planned, no date). quilt-mhs is built
against the *announced shape*: a quilt controller drives MHS devices
through the 5+1 quilt opcodes, and a quilt runtime can itself be served as
an MHS device. It **runs today on a simulated lab** — six mock instruments
with real envelope enforcement, no hardware, no SDK, no network — and it
is built for the day the real spec lands: everything that can vary sits
behind one trait, and every guess is tagged `A-n` in
[MHS-SPEC-WATCH.md](MHS-SPEC-WATCH.md) with the code that changes if the
guess is wrong.

**What runs today, from a shell, from an agent harness, from any language
or from Rust:**

- a **`quilt-mhs` CLI** — read and write channels, run code files and
  scenarios, check a transport against the conformance suite, and serve
  one ([docs/CLI.md](docs/CLI.md));
- an **MCP server** (`quilt-mhs mcp`) that exposes a lab as ten tools an
  agent harness can call ([docs/AGENT-GUIDE.md](docs/AGENT-GUIDE.md));
- a **wire protocol** — newline-delimited JSON over stdin/stdout, with a
  pure-stdlib Python reference client (`examples/python/mhs.py`);
- **devices defined in JSON** (`examples/devices/`) and a reusable
  simulator (`SimDevice`, `Lab`) ([docs/device-cookbook.md](docs/device-cookbook.md));
- **runnable scenarios** with expectations, including refusals stated as
  facts (`examples/*.json`);
- a **conformance suite** (C1..C17) any transport must pass — including
  tests that lying transports *fail* it — plus preflight (dry-run a write),
  an optional **hash-chained audit log**, and operator-side fault injection;
- the quilt→MHS **controller adapter** (`QuiltMhsAdapter`), the
  quilt-as-MHS-device **substrate profile** (`QuiltDeviceProfile`) and
  in-process **inter-quilt federation** ([docs/integration-guide.md](docs/integration-guide.md));
- **runnable Rust examples** for every surface, under
  `crates/quilt-mhs/examples/` (`cargo run -p quilt-mhs --example
  quickstart`).

## Who is this for

| You are | You want | Reach for |
|---|---|---|
| an **agent author** | to let a model operate lab devices today, with the device — not the model's politeness — enforcing every limit **its manifest declares**. The interlock is only as strong as the process boundary in front of it: any peer that can write the MCP or wire stdin can also grant itself one, so that boundary is the harness's to own ([SECURITY.md](SECURITY.md)) | the MCP server (`quilt-mhs mcp`) and the CLI; [docs/AGENT-GUIDE.md](docs/AGENT-GUIDE.md) |
| a **device vendor** | to port an instrument without writing Rust, or with a few lines of it | a JSON device spec (`examples/devices/thermal-bath.json`) or `SimDevice::new(..).with_lag(..)`; [docs/device-cookbook.md](docs/device-cookbook.md) |
| a **safety or quality engineer** | to prove a transport refuses what it should, to dry-run a command, and to keep a tamper-evident record | the conformance suite (`quilt-mhs conformance`), preflight (`mhs_preflight`), the audit log (`quilt_mhs::audit`), fault injection (`disturb`, `serve --allow-faults`) |
| a **quilt runtime author** | to drive MHS devices with quilt cells, or to expose a quilt sheet as an MHS device another runtime can operate | `QuiltMhsAdapter`, `QuiltDeviceProfile`, `FederationPair`; [docs/integration-guide.md](docs/integration-guide.md) |

## Quickstart (60 seconds)

You need Rust (the library builds on 1.75; the CLI on 1.85 — see
[Toolchain](#toolchain)) and nothing else. From the repository root:

```bash
cargo test --workspace --all-features
```

This runs every suite in both crates: the 5+1+1 laws, the conformance
suite (and the lying transports that fail it), the devices, the simulator,
JSON device files, scenarios, fault injection, preflight, federation, the
wire protocol, MCP, the audit log, schema drift and three red-team files.

```bash
cargo run -p quilt-mhs-cli -- discover
```

```json
["mock-arm-01","mock-incubator-01","mock-laser-01","mock-microscope-01","mock-plate-handler-01","mock-thermal-01"]
```

```bash
cargo run -p quilt-mhs-cli -- read mock-thermal-01 bath.temperature
```

```json
{"device":"mock-thermal-01","channel":"bath.temperature","value":22.0,"t":0.0}
```

```bash
cargo run -p quilt-mhs-cli -- run examples/laser_lock.json
```

The scenario plays the world's part (a mechanical bump unlocks the laser),
and the controller detects it, sheds load and ramps back — `PASS 19/19
steps`. Every one of the eight files in `examples/` runs this way and
passes, refusals included.

```bash
cargo run -p quilt-mhs-cli -- conformance
```

```text
17 checks: 17 passed, 0 failed, 0 skipped
```

The same Rust, in one screen (`cargo run -p quilt-mhs --example quickstart`
runs a longer tour of the same steps):

```rust
use quilt_mhs::mhs::types::{MhsError, MhsValue};
use quilt_mhs::{MockMHS, QuiltMhsAdapter};

fn main() -> Result<(), MhsError> {
    let bath = "mock-thermal-01".to_string();
    let mut quilt = QuiltMhsAdapter::new(MockMHS::new()); // any MhsClient

    // BIND: two cells become the addresses of two device channels
    quilt.bind_to_device("set", &bath, "bath.setpoint", &[])?;
    quilt.bind_to_device("temp", &bath, "bath.temperature", &[])?;

    // EFFECT is a device write, and the device enforces the envelope
    quilt.effect("set", MhsValue::Float(65.0))?;
    let refused = quilt.effect("set", MhsValue::Float(150.0)).unwrap_err();
    assert!(matches!(refused, MhsError::SafetyViolation(..))); // range 0..=100

    // TICK steps the machine's own loop; VIEW is a pure device read
    quilt.tick(30.0)?;
    let temp = quilt.view("temp")?;
    assert!(matches!(temp, MhsValue::Float(t) if (55.0..56.0).contains(&t)));

    // FORGET removes a cell and every trace of it; a cell that held the
    // last grant on a device aborts that device (parks it) on the way out
    quilt.forget("set")?;
    Ok(())
}
```

## Drive it from an agent (MCP)

Build the binary once, then point any MCP client at it. For Claude Desktop,
in `claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "quilt-mhs": {
      "command": "/absolute/path/to/quilt-mhs/target/debug/quilt-mhs",
      "args": ["mcp"]
    }
  }
}
```

```bash
cargo build -p quilt-mhs-cli
```

puts the binary at `target/debug/quilt-mhs`; the config needs the absolute
path. The server speaks JSON-RPC 2.0 over stdio (one message per line) and
serves the mock lab; `--device <file>…` after `mcp` serves the devices the
files describe instead. It exposes ten tools:

| Tool | Arguments | Result |
|---|---|---|
| `mhs_discover` | `{}` | the device ids |
| `mhs_manifest` | `{device}` | the device's reference file: channels, kinds, ranges, limits, tags |
| `mhs_read` | `{device, channel}` | a sample `{device, channel, value, t}` |
| `mhs_write` | `{device, channel, value}` | a sample — or a refusal |
| `mhs_run_program` | `{steps: [{device, channel, value}…]}` | a receipt `{accepted_steps, completed, abort_reason}` |
| `mhs_abort` | `{device, reason}` | a receipt `{device, reason, latched}` |
| `mhs_grant` / `mhs_release_grant` | `{device, channel}` | `null` |
| `mhs_preflight` | `{device, channel, value}` | `{accepted, violations, requires_grant}` |
| `mhs_poll` | `{dt}` | the device clock after the step |

**The safety rule.** The device enforces; the agent never pre-validates and
never second-guesses a refusal. A refusal is a tool result with
`isError: true` whose text is `{"kind", "message"}`, and three kinds must
never be retried as they stand: `safety_violation` (change the value to
fit the manifest), `grant_required` (take a grant with `mhs_grant` — only
with an operator's approval — then write), and `aborted` (stop; only a
human operator clears a latch, and no tool exists that does). There is no
fault-injection tool and there never will be. The full protocol, the
error classes and a worked session are in
[docs/AGENT-GUIDE.md](docs/AGENT-GUIDE.md).

## Any language is a transport

The wire protocol is how a process that is not Rust — an instrument
driver's SDK, a test harness, a shell script — becomes an MHS transport, or
drives one:

1. **Framing** — UTF-8, one JSON object per line, each line ends with `\n`.
2. **Request** — `{"id": 1, "method": "write", "params": {"device": …,
   "channel": …, "value": …}}`; a request with no `id` is a notification:
   acted on, never answered.
3. **Response** — `{"id": 1, "ok": true, "result": …}` or `{"id": 1,
   "ok": false, "error": {"kind", "message", "detail"}}`.
4. **Values** are plain JSON scalars, never a tagged object; a double
   crosses exactly. `poll` alone also takes `"nan"`, `"inf"`, `"-inf"` so
   that a device can be seen refusing them.
5. **Errors** carry a stable `kind` — the seven `MhsError` spellings plus
   `bad_request`, `method_not_found` and `forbidden`.

The normative text, with every method, parameter and example line, is the
module doc of `quilt_mhs::mhs::wire`
(`crates/quilt-mhs/src/mhs/wire.rs`). A reference client in pure-stdlib
Python ships in `examples/python/mhs.py`; with the binary on `PATH`:

```bash
cargo build -p quilt-mhs-cli
PATH="$PWD/target/debug:$PATH" python3 examples/python/mhs.py
```

or without putting it on `PATH`:

```bash
python3 examples/python/mhs.py --serve-command ./target/debug/quilt-mhs serve
```

Either way it starts a lab with `quilt-mhs serve`, discovers it, reads the
bath, sets its setpoint to 65, steps the clock 30 s, reads 55.4 °C, and
aborts — one JSON line per step.

## Define a device in JSON

A device is a manifest (the reference file), an optional initial state and
optional first-order links between channels. This is a complete, valid
device (`stirrer.json`):

```json
{
  "manifest": {
    "device_id": "stirrer-01", "model": "Stirrer S1", "firmware": "1.0.0",
    "tags": ["Magnetic stirrer, 0 to 1500 rpm; above 1200 rpm a 1 L beaker climbs the walls."],
    "readable": [{ "name": "rpm", "unit": "rpm", "writable": false, "range": [0, 1500] }],
    "writable": [{ "name": "rpm.target", "unit": "rpm", "writable": true, "range": [0, 1500] }],
    "safety": { "channel_limits": { "rpm.target": [0, 1500] }, "max_write_rate_hz": {},
                "destructive_requires_grant": true, "abort_supported": true },
    "transport": "mock"
  },
  "state": { "rpm": 0, "rpm.target": 0 },
  "lag": [{ "actual": "rpm", "source": "rpm.target", "tau_s": 1.5 }]
}
```

Nothing in it is served until the manifest passes `validate()` (15 rules)
and every state key names a declared channel with a value of the right
kind. A `--wire` transport is checked the same way once, at startup, before
`serve` or `mcp` will expose it — a snapshot, not a per-call re-check
(SECURITY.md). The loader is the CLI's `--device` flag, or `quilt_mhs::mhs::file`
from Rust:

```bash
cargo run -p quilt-mhs-cli -- --device stirrer.json write stirrer-01 rpm.target 600
cargo run -p quilt-mhs-cli -- --device stirrer.json conformance
```

```rust
use quilt_mhs::mhs::file::load_lab;
use std::path::PathBuf;

let lab = load_lab(&[PathBuf::from("stirrer.json")])?;
```

A `SimDevice` built in Rust goes through the same checks. Both recipes,
the 15 rules as a table and what conformance demands of a device are in
[docs/device-cookbook.md](docs/device-cookbook.md).

## Architecture

Everything that can vary sits behind one trait. The controller knows only
`MhsClient` and the types in `mhs::types`; every box below the port is an
implementation of it or a wrapper around one. The same diagram, with the
reasoning behind it, is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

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

- **One seam.** A new transport — the real SDK, a wire client, a device
  loaded from JSON — is one new `impl MhsClient`. The conformance suite is
  how you know it is honest.
- **PORT 2 is PORT 1 turned around.** A `QuiltDeviceProfile` *serves* a
  quilt sheet as an MHS device and, at the same time, *implements*
  `MhsClient` over itself, so an adapter can drive a sheet with no plumbing
  at all.
- **Federation is two controllers crossed.** `FederationPair::demo()`
  wires two sheets so that each runtime sees the other only as an MHS
  device. The link is in-process today (`Arc<Mutex<QuiltDeviceProfile>>`);
  a real transport replaces the body of its methods and nothing else.

## Safety model in one screen

**The device checks every write, in a fixed order; the first failure wins
and a refused write changes nothing** — not the value, not the clock, not
the write-rate bookkeeping.

| # | Question | Refused with |
|---|---|---|
| 1 | Is the device latched after an abort? | `aborted` |
| 2 | Does the channel exist, and may it be written? | `unknown` |
| 3 | Is the value finite and of the channel's `kind` (`number`, `bool`, `text`, `enum`)? | `bad_value` |
| 4 | Is it inside the channel's declared range, its enforced limit and its write-rate limit? | `safety_violation` |
| 5 | Is the channel `destructive` with no interlock grant held? | `grant_required` |

The envelope (4) is checked **before** the interlock (5) on purpose (A-12):
an out-of-limit value is wrong whoever is asking, and answering "get a
grant" would send the agent down the wrong recovery path. Kind (3) is
checked before range because a range check only sees numbers — that is
exactly how a string once landed on a numeric setpoint.

**Abort parks, latches, and drops every grant (A-9, A-13).** An abort parks
every writable channel at its *park value* — zero when its bound contains
zero (a joint rests at 0°, it is not commanded to −90°), otherwise the floor
of that bound (a heater or a pump goes to its minimum), where the bound is
the declared `range` or, if that is absent, the limit `channel_limits`
enforces; a `bool` or `text` channel parks at the value its manifest
declares, because which end is safe is the vendor's fact and not a guess.
The value an estop stores is one a command write could have written: the
same envelope gates both, and a writable channel that cannot name such a
value is refused as a manifest (`UnparkableWritable`) rather than served
and then left live by the stop. An abort then refuses
every write and every grant until an **operator** clears the latch
(`Lab::clear_abort`, `QuiltDeviceProfile::clear_abort`; deliberately not
on `MhsClient`, not a CLI command, not an MCP tool). The first reason that
latched a device is the one it keeps. A program (code file) that trips the
envelope stops at the refused step, reports how many steps it accepted,
and latches every device it had touched.

**Grants are explicit and forgettable (A-7, A-10).** A `destructive`
channel is writable only while a grant is held for `(device, channel)`; a
grant on one device never unlocks another. At the controller, grants are
held by cells; forgetting the last holder of a grant releases it at the
transport and aborts the device. A grant cannot be taken on a latched
device.

**Fault injection is physics, not a command (A-15).** `disturb` sets a
channel without asking the envelope — a lock breaks, a door blows open —
and is journaled under its own name so the world's doing is never mistaken
for the agent's. It exists only on simulators: `serve --allow-faults`
switches it on for a wire server (the default is `forbidden`), scenario
files have a `disturb` step, and `Lab::disturb` is the Rust entry point.
No MCP tool and no agent CLI command exposes it, a transport facing real
hardware must not implement it, and even a disturbance cannot put a string
where a number belongs or NaN anywhere.

**What preflight proves.** `mhs_preflight` / `quilt-mhs preflight` /
`MhsClient::preflight` answers "would this write be accepted?" without
touching the device (A-18). Which answer you get depends on the transport
behind it: the mock lab and devices loaded from files run their real
envelope check (so a latched device answers `aborted` and a rate-limited
channel reports the rate window), while a transport that only publishes a
manifest — anything over the wire — answers from the manifest alone and
reports `requires_grant` as a requirement, not a verdict. Either way it is
a prediction, not a permission: the write is checked again.

**What the audit log proves — and does not.** `AuditLog<C>` (feature
`audit`) wraps any transport and records every call — fault injection
included — in a SHA-256 hash chain. `verify()` proves that the records
present are unmodified, in order, complete in the middle and numbered from
1; `verify_against(pinned_head)` proves the tail was not truncated, once
someone pins the head somewhere the log cannot reach. It does not prove who
issued a command (nothing authenticates anyone), that the host clock was
right, or anything about a call that never returned. Details:
`quilt_mhs::audit` and [SECURITY.md](SECURITY.md).

## Layout

```
crates/quilt-mhs/            the library (MSRV 1.75)
  src/mhs/                   PORT 1 — the MHS seam
    types.rs                   manifest, channels, envelope, values, errors (A-tagged)
    client.rs                  MhsClient trait: six required + five provided methods
    mock.rs                    the six mock devices; MockMHS is an alias for Lab
    sim.rs                     SimDevice (envelope, lag, park) and Lab (clock, grants, journal)
    file.rs                    DeviceSpec: devices from JSON, validated before serving
    wire.rs                    the wire protocol (WireServer, WireClient)
    scenario.rs                scenario files and the runner
    conformance.rs             C1..C17, run against any MhsClient
  src/mcp/                   the MCP server (McpServer) and client (McpClient)
  src/audit/                 AuditLog (feature `audit`)
  src/controller/            QuiltMhsAdapter: the 5+1 opcodes over MhsClient
  src/device/                PORT 2 — QuiltDeviceProfile, SheetRuntime, federation
  src/bin/gen_schemas.rs     regenerates schemas/ (drift-checked by test)
  examples/                  runnable Rust examples for every surface (see its README)
  tests/                     laws, conformance, devices, sim, file_device, scenarios,
                             fault_injection, preflight, federation, wire, mcp, audit,
                             schemas, api_surface, red_team, red_team_surfaces,
                             red_team_agent
crates/quilt-mhs-cli/        the `quilt-mhs` binary (MSRV 1.85, because of clap)
examples/                    eight runnable scenarios, four vocabulary examples,
  devices/                   two JSON devices, python/mhs.py (reference client)
schemas/                     generated JSON schemas
docs/                        ARCHITECTURE, AGENT-GUIDE, CLI, device-cookbook,
                             integration-guide, RUNNABLE-LAB-PLAN, diff-day-runbook,
                             RELEASING
PORTING.md                   porting to the real SDK, or to any other MHS-shaped system
MHS-SPEC-WATCH.md            every sourced fact (F-n) and every assumption (A-1..A-18)
```

## Tests

```bash
cargo test --workspace --all-features
```

runs, in `crates/quilt-mhs/tests/` and `crates/quilt-mhs-cli/tests/`:

- `laws.rs` — the 5+1+1 laws through the adapter: BIND idempotence, LINK
  transitivity, EFFECT associativity, VIEW purity, TICK monotonicity,
  super-relevance, FORGET completeness (grants released, machine parked
  and latched).
- `conformance.rs` — the mock lab and a quilt device profile pass C1..C17;
  a clamping transport, a string-accepting one, a NaN-tick-accepting one
  and a grant that leaks across devices each **fail** it; a skip is only
  acceptable with a reason.
- `devices.rs`, `sim.rs`, `file_device.rs` — every mock device's manifest
  and dynamics; the simulator's refusals; JSON device files, including
  every way a file can be wrong.
- `scenarios.rs` — the eight examples run to their last step; an error
  expectation passes only when the step fails that way.
- `fault_injection.rs`, `preflight.rs`, `federation.rs`, `api_surface.rs`,
  `schemas.rs` (committed schemas match the generated ones),
  `audit.rs` (the chain, tampering, truncation, pinning).
- `red_team.rs`, `red_team_surfaces.rs`, `red_team_agent.rs` —
  adversarial probes written against the public API only, against the
  core, the lab substrate and the agent-facing surfaces; the tests that
  once found defects now pin the fixes.
- `wire.rs`, `mcp.rs` — and the **differential proofs**: the conformance
  report over the wire, over MCP in memory and over MCP through a stdio
  transport, and through the audit log, is identical, check for check, to
  the report of calling the mock directly.

CI (`.github/workflows/ci.yml`) runs rustfmt, clippy with warnings denied,
the workspace tests on stable, the library on Rust 1.75.0, a strict rustdoc
build, and a publish dry-run of both crates.

## Toolchain

- **Library (`quilt-mhs`): Rust 1.75 or newer.** This is the workspace
  `rust-version`; CI builds and tests the library on 1.75.0.
- **CLI (`quilt-mhs-cli`): Rust 1.85 or newer**, because `clap` 4.6
  requires it. CI builds the CLI on stable only.
- No `rust-toolchain` file: `rustup`'s default stable toolchain is what CI
  uses. Dependencies are `serde`, `serde_json`, `schemars` and (behind the
  `audit` feature) `sha2`; the CLI adds `clap`.

## Honest status

- **No real MHS specification exists yet.** Everything MHS-specific is
  press-derived (F1..F19) or assumption-tagged (A-1..A-18) in
  [MHS-SPEC-WATCH.md](MHS-SPEC-WATCH.md). The MCP tool names, the wire
  protocol and preflight are ours; the real SDK will name its own.
- **The lab is simulated.** Six mock devices with first-order lag
  dynamics; no real hardware is driven, and nothing here has been assessed
  against a machinery-safety standard.
- **Synchronous, single writer.** The core is sync and federation is
  in-process behind a mutex. Concurrent writers, a read racing a write,
  and a write landing after an abort (TOCTOU) are **not modeled**; there is
  no authentication, and the wire protocol and MCP server inherit the trust
  model of whoever can start them.
- **The controller adapter's cell model is the minimal reference shape.**
  The intended production path is swapping `SheetRuntime` for quilt-rust's
  `QuiltEngine` behind the same surface.
- **Not an Anthropic product**, not affiliated; this is an ecosystem
  adapter built the day of the announcement.

## Sources (all 2026-08-27)

- [Anthropic — Previewing the Model Hardware Standard][anth]
- [Reuters — Anthropic unveils new framework allowing AI agents to operate physical devices][reut]
- [CNBC — Anthropic pushes into physical world with new standard][cnbc]
- [TNW — Anthropic tests a new standard for Claude to work with factory and lab hardware][tnw]
- [kingy.ai — Anthropic Model Hardware Standard (MHS) Explained][king]

[anth]: https://www.anthropic.com/news/model-hardware-standard-research-preview
[reut]: https://www.reuters.com/technology/anthropic-unveils-new-framework-allowing-ai-agents-operate-physical-devices-2026-08-27/
[cnbc]: https://www.cnbc.com/2026/08/27/anthropic-pushes-into-physical-world-with-new-standard-to-help-ai-agents-operate-machines.html
[tnw]: https://thenextweb.com/news/anthropic-model-hardware-standard-mhs-eu-machinery-regulation-2027
[king]: https://kingy.ai/blog/anthropic-model-hardware-standard/

Related quilt repos: [quilt-cellular-arch](https://github.com/SuperInstance/quilt-cellular-arch)
(the 5+1 opcodes, the laws, the framework) · [quilt-rust](https://github.com/SuperInstance/quilt-rust)
(the reference engine this adapter targets) · [quilt-esp32](https://github.com/SuperInstance/quilt-esp32)
(the metal precedent: `qm_opcodes` on S3).

Apache-2.0.
