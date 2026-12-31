# Integration Guide — wiring MHS into Rust

**Audience:** a Rust developer wiring the MHS seam into a program — an
agent loop, a controller, a test harness, a quilt runtime. By the end you
will know the one trait everything sits behind, how the quilt opcodes map
onto it, which transports exist today, how to handle every refusal, and
how two quilt runtimes drive each other. Every snippet below compiles
against the crate as it ships.

If you are wiring an *agent harness* rather than Rust, the MCP server and
the CLI do this job without a line of Rust
([AGENT-GUIDE.md](AGENT-GUIDE.md), [CLI.md](CLI.md)); this guide is for
the code behind them. Longer runnable tours of each surface live under
`crates/quilt-mhs/examples/` (`cargo run -p quilt-mhs --example <name>`;
see its `README.md`).

## 1. The seam: `MhsClient`

`quilt_mhs::MhsClient` (in `mhs::client`) is what the controller needs
from *any* MHS-shaped system. It is deliberately synchronous — the quilt
core is sync, and asynchrony happens at the boundary — and object-safe,
so a transport can be chosen at run time. Six methods are required:

| Method | Contract |
|---|---|
| `discover() -> MhsResult<Vec<DeviceId>>` | the device ids this transport can reach (A-3) |
| `manifest(&DeviceId) -> MhsResult<DeviceManifest>` | a device's reference file, exactly as the device declares it; run `validate()` before trusting it |
| `read(&DeviceId, &str) -> MhsResult<Sample>` | one channel's value with the device clock; **pure** |
| `write(&DeviceId, &str, MhsValue) -> MhsResult<Sample>` | enforce the envelope, then land the value; a refusal leaves the device unchanged |
| `run_program(Vec<Command>) -> MhsResult<ProgramReceipt>` | the steps in order, all-or-abort |
| `abort(&DeviceId, &str) -> MhsResult<AbortReceipt>` | latch one device; refuse writes until an operator clears it (A-6) |

Five more are provided with defaults a transport overrides when it can do
better:

| Method | Default | Override when |
|---|---|---|
| `hold_grant`, `release_grant` | refuse with `Transport` | the transport has an interlock surface (A-7); one without it must also refuse destructive *writes* |
| `poll(f64) -> MhsResult<f64>` | refuse with `Transport` | device time can be stepped (A-8); the adapter treats a refusal as "time advances elsewhere" |
| `disturb` | refuse with `Transport` | never for a transport facing real hardware (A-15); simulators only |
| `preflight` | decide from the manifest | the transport can answer from its real envelope, as the lab does |

The guarantees every implementation must honour: reads are pure; a
rejected write changes nothing (no "clamp and accept"); and the envelope
is checked in a fixed order — latched, channel, kind, range/limit/rate,
then the interlock — which the conformance suite pins. A new transport is
one `impl MhsClient` and a green `run_conformance` (see
[PORTING.md](../PORTING.md)).

## 2. The controller: `QuiltMhsAdapter`

`QuiltMhsAdapter<C: MhsClient>` maps the 5+1 quilt opcodes onto that
trait. It knows nothing else about the transport.

| Opcode | Method | What lands on the transport |
|---|---|---|
| `BIND(name, value)` | `bind`, `bind_to_device` | `bind_to_device` fetches and validates the manifest, reads the channel once, and refuses to replace a live cell |
| `LINK(a, b)` | `link` | nothing yet; links carry propagation |
| `EFFECT(target, v)` | `effect`, `effect_batch` | a `write` on every device-bound cell reached along links, in order; a refusal puts every local cell back |
| `VIEW(target)` | `view` | a `read` on a device-bound cell; pure |
| `TICK(dt)` | `tick` | `poll(dt)`; the quilt clock advances only when the transport accepted the step |
| `FORGET(x)` | `forget` | releases the cell's grants at the transport and, when it held the last grant on a device, aborts (parks) that device (A-10) |

The 5+1+1 laws hold through the adapter on every transport, because the
adapter is the one that journals: BIND idempotence, LINK transitivity,
EFFECT associativity, VIEW purity, TICK monotonicity, super-relevance
(how many hands a channel serves), FORGET completeness.

```rust
use quilt_mhs::mhs::types::{MhsError, MhsValue};
use quilt_mhs::{MockMHS, QuiltMhsAdapter};

fn main() -> Result<(), MhsError> {
    let arm = "mock-arm-01".to_string();
    let mut quilt = QuiltMhsAdapter::new(MockMHS::new());

    // BIND: idempotent for a local cell; a device binding checks the manifest
    quilt.bind("gain", MhsValue::Float(2.0))?;
    quilt.bind("gain", MhsValue::Float(2.0))?; // the same bind again: a no-op
    quilt.bind_to_device("joint", &arm, "joint1.target", &[])?;

    // LINK: an EFFECT on `gain` propagates along the link to the device
    quilt.link("gain", "joint")?;
    let written = quilt.effect("gain", MhsValue::Float(30.0))?;
    assert_eq!(written.len(), 1); // one write landed on joint1.target

    // VIEW is pure; TICK advances the quilt clock and the device loop
    assert_eq!(quilt.view("joint")?, MhsValue::Float(30.0));
    quilt.tick(1.0)?;

    // A destructive channel needs a grant, held by a live cell
    quilt.bind_to_device("grip", &arm, "gripper.cmd", &[])?;
    let refused = quilt.effect("grip", MhsValue::Float(1.0)).unwrap_err();
    assert!(matches!(refused, MhsError::GrantRequired(_)));
    quilt.grant("grip", &arm, "gripper.cmd")?;
    quilt.effect("grip", MhsValue::Float(1.0))?;

    // FORGET: forgetting the last grant holder aborts (parks) the device
    let receipt = quilt.forget("grip")?;
    assert_eq!(receipt.grants_released, 1);
    assert_eq!(receipt.devices_aborted, vec![arm.clone()]);
    Ok(())
}
```

`effect` returns the samples the device wrote, in order. If the device
refuses, every *local* cell on the chain is put back — the quilt's picture
of the machine never disagrees with the machine — while writes that had
already landed on a device stay (a device cannot be un-written) and
remain in the adapter's journal. `interlocks()` shows which cells hold
which grants; `client_mut()` reaches the transport for what the adapter
does not wrap (`run_program`, `discover`, `manifest` have their own
forwarders too).

## 3. Transports

Everything below `MhsClient` is interchangeable behind a box:

```rust
use quilt_mhs::audit::AuditLog;
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::types::MhsValue;
use quilt_mhs::mhs::wire::WireClient;
use quilt_mhs::{MockMHS, QuiltDeviceProfile};
use std::io::{BufReader, BufWriter};
use std::process::{Command, Stdio};

fn main() -> Result<(), quilt_mhs::mhs::types::MhsError> {
    // Any transport, chosen at run time, behind one box.
    let mut lab: Box<dyn MhsClient> = Box::new(MockMHS::new());
    let mut sheet: Box<dyn MhsClient> = Box::new(QuiltDeviceProfile::demo("quilt-demo"));
    println!("{} devices; the sheet is {:?}", lab.discover()?.len(), sheet.discover()?);

    // A wire client over any Read/Write pair: here the pipes of a served lab.
    let mut server = Command::new("./target/debug/quilt-mhs")
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let reader = BufReader::new(server.stdout.take().unwrap());
    let writer = BufWriter::new(server.stdin.take().unwrap());
    let mut wire = WireClient::new(reader, writer);
    let sample = wire.write(&"mock-thermal-01".to_string(), "bath.setpoint", MhsValue::Float(65.0))?;
    println!("over the wire: {sample:?}");

    // An audit log in front of any transport: every call is recorded in a
    // SHA-256 chain, and every result passes through unchanged.
    let mut logged = AuditLog::new(MockMHS::new());
    let _ = logged.write(&"mock-thermal-01".to_string(), "bath.setpoint", MhsValue::Float(65.0))?;
    logged.verify().expect("the chain is intact");
    println!("{}", logged.to_jsonl());
    Ok(())
}
```

- **`Lab` / `MockMHS`** (`mhs::sim`) — the simulator. `MockMHS::new()` is
  the six-device lab; `Lab::empty()` plus `add_device`, or `Lab::from_devices`,
  builds any other from `SimDevice`s. The lab's `clear_abort` and `disturb`
  are deliberately **not** on the trait: an agent does not unlatch its own
  abort, and physics does not ask the envelope.
- **`QuiltDeviceProfile`** (`device`) — PORT 2, a quilt sheet served *as*
  an MHS device; it implements `MhsClient` over itself, so an adapter
  drives a sheet with no plumbing. Its manifest is rebuilt on every call,
  each channel's kind inferred from the cell's current value.
- **`WireClient<R, W>`** (`mhs::wire`) — the client end of the wire
  protocol over any `BufRead`/`Write` pair: a subprocess's pipes, a
  socket, a test's in-memory buffer. On the other end, `WireServer::new`
  serves any client (`with_faults` only for simulators), and `serve`
  drives a client you keep a handle on. A call through the wire returns
  exactly what the wrapped client returns, error variant included.
- **`AuditLog<C>`** (`audit`, feature `audit`) — wraps any transport and
  records every call in a hash chain; transparent to the caller. What it
  proves, and what it cannot, is in [SECURITY.md](../SECURITY.md) and the
  module doc.
- **`FederationLink`** (`device::federation`) — a transport handle to a
  remote quilt runtime (below).
- **`Box<dyn MhsClient>`** — implements the trait by forwarding, so code
  that picks a transport at run time has one adapter type; `scenario::run`
  takes `QuiltMhsAdapter<Box<dyn MhsClient>>`.

Devices loaded from JSON (`mhs::file::load_device`, `load_lab`) are
`SimDevice`s and `Lab`s; see [device-cookbook.md](device-cookbook.md).

## 4. Refusals: handle them by class

`MhsError` is `#[non_exhaustive]` — match with a catch-all — and
`is_safety()` names the three classes an agent must not retry:

```rust
use quilt_mhs::mhs::types::{MhsError, MhsValue};
use quilt_mhs::{MhsClient, MockMHS};

fn main() -> Result<(), MhsError> {
    let mut lab = MockMHS::new();
    let arm = "mock-arm-01".to_string();

    // Preflight: would this write be accepted? The mock answers from its
    // real envelope (a transport that only publishes a manifest answers
    // from the manifest).
    let report = lab.preflight(&arm, "joint1.target", MhsValue::Float(250.0))?;
    assert!(!report.accepted);
    println!("{:?}", report.violations);

    match lab.write(&arm, "joint1.target", MhsValue::Float(250.0)) {
        Ok(_sample) => unreachable!("250 deg is outside the envelope"),
        Err(e) if e.is_safety() => {
            // SafetyViolation | GrantRequired | Aborted: do not send the same
            // write again. Change the value, take a grant, or ask an operator.
            println!("refused: {e}");
        }
        Err(MhsError::Unknown(what)) => panic!("wrong device or channel: {what}"),
        Err(e) => panic!("caller or transport fault: {e}"),
    }
    Ok(())
}
```

| Variant | When | Recovery |
|---|---|---|
| `SafetyViolation(key, why)` | outside the range, the enforced limit or the write rate | change the value; never clamp-and-retry on the caller's own initiative |
| `GrantRequired(key)` | destructive channel, no grant held | `hold_grant`, write, `release_grant` when done |
| `Aborted(reason)` | the device is latched | stop; an operator calls `clear_abort` |
| `BadValue(why)` | wrong kind for the channel, a non-finite number, not a value at all | fix the value's shape |
| `Unknown(key)` | no such device or channel (on the lab, also a channel that is not writable) | re-read the manifest |
| `NotMonotonic` | a tick that is not finite and positive | fix the step |
| `Transport(why)` | io, a server that cannot be reached, an unsupported call | may be transient; the caller decides |

The envelope is checked before the interlock, so an out-of-range write to
a destructive channel is a `SafetyViolation`, not a `GrantRequired`: do not
go and fetch a grant for a value that will be refused anyway. A transport
that clamps instead of rejecting is a *lying transport*; conformance C5
catches it. Do not write one.

## 5. Preflight

`MhsClient::preflight(device, channel, value)` answers "would this be
accepted?" without touching the device (A-18) and returns a
`PreflightReport { accepted, violations, requires_grant }`. Two things to
know:

- **Which answer you get depends on the transport.** The default decides
  from the manifest: kind, range and limit, listing every violation; it
  cannot see the latch, the rate window or held grants. `Lab` overrides
  it with its real envelope check: a latched device is `Err(Aborted)`, a
  rate-limited channel reports the rate window, and `violations` carries
  the one reason the device would give first. Over the wire there is no
  `preflight` method, so a `WireClient` (and anything served through it)
  uses the default.
- **It is a prediction, not a permission.** `write` checks the envelope
  again, and nothing a preflight did — no state, no clock, no rate-limit
  entry — is remembered.

## 6. Federation: two quilt runtimes, one seam

`QuiltDeviceProfile` is PORT 2 turned around: a quilt sheet served *as* an
MHS device, and at the same time an `MhsClient` over itself. That makes
the intra-quilt loop free (an adapter drives a sheet with no plumbing) and
the inter-quilt loop small. `FederationLink` is the transport handle
between two runtimes — today an `Arc<Mutex<QuiltDeviceProfile>>` in one
process — and `FederationPair::demo()` wires two demo sheets so that each
runtime sees the other only as an MHS device:

- `pair.a` is a controller whose transport is a link to sheet **B**; every
  effect issued here lands on B's sheet.
- `pair.b` is the mirror image: its transport is a link to sheet **A**.
- `pair.sheet(PairSide::A)` is an operator-side peek at a sheet, for
  assertions only; it bypasses the envelope.

The envelope holds across the link exactly as it holds on the mock: a
destructive cell needs a grant, FORGET parks the federated sheet, and a
rejected program step latches the device whose step was refused.
`tests/federation.rs` is the executable spec. The day a real transport
lands, `FederationLink` is the single file that changes: swap the body of
its methods for the transport and the federation tests run unchanged
against real remote runtimes.

## 7. When the spec actually lands

Replace the transport, not the code above it: one `impl MhsClient` over
the official SDK (or over its MCP server, if that is how it is carried),
the same conformance suite, the same adapter, the same error handling.
The vocabulary — `mhs::types` — is the second file that may change. The
procedure is [PORTING.md](../PORTING.md); the on-call checklist is
[diff-day-runbook.md](diff-day-runbook.md).
