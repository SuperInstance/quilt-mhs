# The `quilt-mhs` CLI

**Audience:** anyone driving an MHS transport from a shell — an engineer
on a bench, a script, a CI job. Every command and every output below was
run against the crate as it ships. The binary lives in the
`quilt-mhs-cli` crate: `cargo run -p quilt-mhs-cli -- <command>` builds
and runs it in one go (the `--` separates cargo's arguments from the
binary's), and `cargo build -p quilt-mhs-cli` leaves it at
`target/debug/quilt-mhs`.

## What every command has in common

- **One JSON document on stdout**, compact by default and indented under
  `--pretty`; `conformance` and `run` print the text the library produces
  instead. A sample's `value` is plain JSON (`22.0`, `true`, `"A1"`).
- **`--quiet`** prints nothing for the commands that change the device
  (`write`, `program`, `abort`, `grant`, `release`, `tick`); a failure
  still goes to stderr.
- **A failure is one JSON object on stderr and exit status 1:**
  `{"error": {"kind": "<snake_case>", "message": "<what happened>"}}`.
  `kind` is one of `unknown`, `safety_violation`, `grant_required`,
  `aborted`, `bad_value`, `not_monotonic`, `transport` — the spellings
  the wire protocol and the MCP server use too.
- **Exit status 2** for a command line that cannot be parsed or mixes
  options that do not go together (two transport flags, a transport flag
  next to `run`, a blank `--reason`); clap's own message explains.
- **Exit status 0** means the command did what was asked. A `preflight`
  that predicts a refusal is still 0 — a verdict was asked for and
  given — while a `program` that did not complete, a `conformance` with a
  failed check and a `run` with a failed step are 1.

```bash
cargo run -p quilt-mhs-cli -- write mock-thermal-01 bath.setpoint 150
```

```json
{"error":{"kind":"safety_violation","message":"safety violation on mock-thermal-01:bath.setpoint: value Int(150) outside declared range (0.0, 100.0)"}}
```

## The transport flags, and what is remembered between commands

Three global flags choose the transport a command talks to; at most one
may be given, before or after the command:

| Flag | Transport |
|---|---|
| (none), or `--mock` | the built-in six-device mock lab |
| `--device <FILE>…` | a lab hosting the device each JSON device spec file describes ([device-cookbook.md](device-cookbook.md)); several files are several devices |
| `--wire <COMMAND>…` | a subprocess speaking the wire protocol on its stdin/stdout, driven through a `WireClient` |

`--device` and `--wire` take **every word after them, up to the command**:
write the flag before the command or last on the line, never between a
command and its arguments. Both of these run `discover` against the
server `quilt-mhs serve`:

```bash
cargo run -p quilt-mhs-cli -- --wire ./target/debug/quilt-mhs serve discover
cargo run -p quilt-mhs-cli -- discover --wire ./target/debug/quilt-mhs serve
```

`--wire` has no shell — the command line is split on whitespace, nothing
is quoted or expanded, and a server whose command has a space in an
argument needs a wrapper script. The server's stderr is inherited.

**Nothing is remembered from one command to the next.** Every command
builds its transport afresh: the mock lab and devices loaded from files
start again at `t = 0`, unlatched, with no grants held, and `--wire`
starts its server again. A grant taken by one `grant` command is gone
before the next command runs, and a `tick` on its own advances a lab
nothing has written to. To keep state between steps, do several things in
**one code file** (`program`), or in **one scenario** (`run`), or keep one
lab alive behind a wire server and send every command to it with
`--wire`.

## The commands

### `discover` — list the devices

```bash
cargo run -p quilt-mhs-cli -- discover
```

```json
["mock-arm-01","mock-incubator-01","mock-laser-01","mock-microscope-01","mock-plate-handler-01","mock-thermal-01"]
```

A JSON array of device ids in alphabetical order — the first call to make
against an unknown transport.

### `manifest <DEVICE>` — print one device's reference file

```bash
cargo run -p quilt-mhs-cli -- manifest mock-thermal-01 --pretty
```

The manifest as JSON: `device_id`, `model`, `firmware`, `tags`,
`readable` and `writable` (each channel with `name`, `unit`, `range`,
`destructive`, `kind`), `safety` (`channel_limits`, `max_write_rate_hz`,
`destructive_requires_grant`, `abort_supported`) and `transport`. The
mock lab and devices loaded from files are validated before they are
served; a transport you do not control may declare anything, so read the
ranges before you write.

### `read <DEVICE> <CHANNEL>` — read one channel

```bash
cargo run -p quilt-mhs-cli -- read mock-thermal-01 bath.temperature
```

```json
{"device":"mock-thermal-01","channel":"bath.temperature","value":22.0,"t":0.0}
```

Pure: it changes nothing and does not advance `t`, the device clock in
seconds. A channel that exists but holds no value reads `null`.

### `write <DEVICE> <CHANNEL> <VALUE>` — write one channel

```bash
cargo run -p quilt-mhs-cli -- write mock-thermal-01 bath.setpoint 65
cargo run -p quilt-mhs-cli -- write mock-thermal-01 bath.setpoint hot
cargo run -p quilt-mhs-cli -- write mock-arm-01 gripper.cmd 0.5
```

```json
{"device":"mock-thermal-01","channel":"bath.setpoint","value":65,"t":0.0}
{"error":{"kind":"bad_value","message":"bad value: mock-thermal-01:bath.setpoint: channel is Number, got Str(\"hot\")"}}
{"error":{"kind":"grant_required","message":"interlock grant required: mock-arm-01:gripper.cmd is destructive"}}
```

`VALUE` is read as JSON first: `65` is an integer, `65.5` a float, `true`
a boolean, `"hot"` a string, `null` no value; text that is not valid JSON
is a bare-word string (so `hot` and `"hot"` are the same string, and
`true` is a boolean even where a string was meant — write `"true"` for
the string). Arrays and objects are not values. The device enforces its
envelope and a refused write changes nothing. **Never retry a
`safety_violation`, `grant_required` or `aborted` as it stands; the same
write is refused again.**

### `program <FILE>` — run a code file

A code file is a JSON object whose only member is `steps`, each step
`{"device", "channel", "value"}` with a plain-JSON value — the same shape
as a scenario's `program` step. For a file `bath.json` holding:

```json
{ "steps": [
    { "device": "mock-thermal-01", "channel": "pump.duty",    "value": 50 },
    { "device": "mock-thermal-01", "channel": "bath.setpoint", "value": 65.0 }
] }
```

```bash
cargo run -p quilt-mhs-cli -- program bath.json
```

```json
{"accepted_steps":2,"completed":true,"abort_reason":null}
```

The device runs the steps itself, in order, and stops at the first it
refuses; every device the program had touched is then latched (aborted),
the receipt says how many steps were accepted and why it stopped, and the
exit status is 1:

```json
{"accepted_steps":1,"completed":false,"abort_reason":"safety violation on mock-thermal-01:bath.setpoint: value Float(200.0) outside declared range (0.0, 100.0)"}
```

A field is spelled exactly or the file is refused, a field may not appear
twice, `steps` may not be omitted, and an empty `steps` list completes.

### `abort <DEVICE> --reason <TEXT>` — stop one device and latch it

```bash
cargo run -p quilt-mhs-cli -- abort mock-thermal-01 --reason "operator: door open"
```

```json
{"device":"mock-thermal-01","reason":"operator: door open","latched":true}
```

Every writable channel is parked at the value its own envelope accepts
(zero when its bound contains zero, otherwise that bound's floor — the
`range`, or the `channel_limits` limit where there is no range; a `bool` or
`text` channel at the `park` its manifest declares), every grant on the
device is dropped, and the device refuses writes and grants until an
operator clears the latch. The reason is required, recorded verbatim and
must say something; a blank one is exit 2. **No CLI command clears a
latch.**

### `grant <DEVICE> <CHANNEL>` and `release <DEVICE> <CHANNEL>` — the interlock

```bash
cargo run -p quilt-mhs-cli -- grant mock-arm-01 gripper.cmd
cargo run -p quilt-mhs-cli -- release mock-arm-01 gripper.cmd
```

```json
null
```

A destructive channel refuses every write until a grant is held; the
range and limit checks still apply to a granted write. Releasing a grant
that is not held changes nothing and is not an error. The grant is held
by the transport, so on a transport built for one command it is gone when
the command ends.

### `preflight <DEVICE> <CHANNEL> <VALUE>` — ask without writing

```bash
cargo run -p quilt-mhs-cli -- preflight mock-thermal-01 bath.setpoint 150
cargo run -p quilt-mhs-cli -- preflight mock-arm-01 gripper.cmd 0.5
```

```json
{"accepted":false,"violations":["value Int(150) outside declared range (0.0, 100.0)"],"requires_grant":false}
{"accepted":true,"violations":[],"requires_grant":true}
```

`VALUE` is read exactly as `write` reads it. The verdict covers the
channel's kind, its declared range and its enforced limit;
`requires_grant` is true for a destructive channel and is a requirement,
not a verdict. A prediction, never a permission: `write` checks the
envelope again. An unknown device or channel is an error, not a verdict.

### `tick <DT>` — advance the device clock

```bash
cargo run -p quilt-mhs-cli -- tick 60
```

```json
60.0
```

Runs each device's own control loop, so a setpoint's physical quantity
moves toward it (the mock bath relaxes with a 20 s time constant, so
`tick 60` moves it most of the way) and prints the new clock. `DT` must
be a finite number greater than zero; anything else is `not_monotonic`
and the clock stays where it was. On a transport built for one command
the clock starts at 0 every time, so `tick` on its own advances a lab
nothing has written to; use `run` for a sequence.

### `conformance` — run the conformance suite

```bash
cargo run -p quilt-mhs-cli -- conformance
cargo run -p quilt-mhs-cli -- --device examples/devices/thermal-bath.json conformance
```

```text
ID    STATUS   CHECK — DETAIL
C1    PASS     discovery returns devices — 6 devices
…
C17   PASS     non-finite ticks are refused — poll(NaN) and poll(inf) refused with NotMonotonic
17 checks: 17 passed, 0 failed, 0 skipped
```

One line per check, C1 to C17; `PASS(A)` marks a check that encodes one
of our assumptions (`A-n`), `SKIP` a check the transport cannot exercise,
with the reason — a skip is not a pass. The single-file bath ends `17
checks: 14 passed, 0 failed, 3 skipped` (no second device, no destructive
channel, no write-rate limit). Exit status is 1 when a check fails. **The
suite aborts a device, runs a program that fails midway and writes a
destructive channel under a grant: run it against a bench device or a
simulator, never a production machine.**

### `run <SCENARIO>` — run a scenario file

```bash
cargo run -p quilt-mhs-cli -- run examples/laser_lock.json
```

```text
laser lock recovery: detect and shed
  0    PASS     bind_device  lock → mock-laser-01:lock.state
  …
  18   PASS     view         lock = 2.0
PASS 19/19 steps
```

A scenario is a JSON file of typed steps with expectations — bind, link,
grant, effect, view, tick, program, disturb, abort, forget — including
`{"error": "<kind>"}`, which passes only when the step *fails* that way.
One line per step (`PASS`, `FAIL`, or `NOT RUN` after the first failure),
then `PASS n/n steps` or `FAIL at step N (op): why`; exit status 1 when a
step fails. The eight files in `examples/` are the executable cookbook
and every one runs to its last step. A scenario runs on the transport its
file names in its `transport` member (`mock`, the default, or
`quilt_demo`, the demo quilt sheet), every run starts from a fresh one,
and **the transport flags are refused with `run`** (exit 2).

### `serve [--allow-faults]` — serve the wire protocol on stdio

```bash
cargo run -p quilt-mhs-cli -- serve
```

Reads newline-delimited JSON requests from stdin, writes one response
line per request to stdout (nothing else ever goes to stdout), and stops
at end of input. Any language that can read and write a line can drive
it (`examples/python/mhs.py` is a reference client), and another
`quilt-mhs` command can drive it with `--wire`. The protocol is
documented in the module doc of `quilt_mhs::mhs::wire`.

`--allow-faults` makes the server answer `disturb` requests, which set a
channel without asking the envelope. Without it:

```bash
echo '{"id":1,"method":"disturb","params":{"device":"mock-laser-01","channel":"lock.state","value":2}}' \
  | cargo run -q -p quilt-mhs-cli -- serve
```

```json
{"id":1,"ok":false,"error":{"kind":"forbidden","message":"fault injection is not allowed on this server: it was started without fault injection","detail":{"Transport":"fault injection is not allowed on this server: it was started without fault injection"}}}
```

The flag exists for simulators and operator consoles — a scenario that
needs the world to misbehave, a test that needs a lock to break — and for
nothing else. Physics does not ask the envelope for permission, so a
server that lets a caller pretend to be physics must be started that way
on purpose, by someone who knows why. **Never start a server an agent can
reach with `--allow-faults`.**

### `mcp` — serve the transport as an MCP server

```bash
cargo run -p quilt-mhs-cli -- mcp
cargo run -p quilt-mhs-cli -- mcp --device examples/devices/thermal-bath.json
```

JSON-RPC 2.0 on stdin/stdout: the transport as ten tools an agent harness
can call. Fault injection is never exposed. The protocol, the tools and
the safety rules are in [AGENT-GUIDE.md](AGENT-GUIDE.md).
