# Device Cookbook — adding a new MHS-shaped device

**Audience:** a vendor porting an instrument to MHS, or a contributor
adding a device to the lab. By the end you will have a device the whole
crate can drive — the CLI, the MCP server, the adapter, the conformance
suite, the scenario runner — defined either in JSON, without a line of
Rust, or in a few lines of Rust. Both recipes below were run against the
crate as it ships.

A device here is a **simulated** one: `SimDevice` enforces the envelope
the manifest declares, latches after an abort, parks its channels, and
moves its channels with first-order lag when the lab's clock is stepped.
It is how an instrument reaches the lab before its driver exists, and how
the vendor's own warnings become part of the envelope. A real instrument
is ported by implementing `MhsClient` over its SDK instead
([PORTING.md](../PORTING.md)); the manifest you write here is the same
reference file that transport will publish.

## Recipe 1 — define a device in JSON

A `DeviceSpec` is one JSON object with three members: `manifest` (the
reference file), `state` (an initial value per channel, optional) and
`lag` (first-order links between channels, optional). This is a complete,
valid device — a magnetic stirrer whose speed follows its target with a
1.5 s time constant. Save it as `stirrer.json`:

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

### The manifest

| Field | What to write |
|---|---|
| `device_id` | unique on the transport, not blank; every command, grant and abort names the device by it |
| `model`, `firmware` | informational |
| `tags` | **not optional in spirit.** Natural-language notes are a core MHS artifact (F8); use the vendor manual's own warnings, verbatim |
| `readable[]`, `writable[]` | the channels an agent may read and may write; a channel in both lists is a read/write channel and its two entries must agree on `range`, `kind` and `destructive` |
| `range` | `[lo, hi]` per channel: what the channel can hold. Every writable `number` channel needs a `range` or a `channel_limits` entry — that is the one omission that is unsafe by default |
| `destructive` | `true` for anything an abort cannot undo (a door lock, a gripper close, a well that overflows). It may only be `true` when `destructive_requires_grant` is `true` |
| `kind` | `number` (the default), `bool`, `text` or `enum`. Write it only when it is not `number`; the device refuses a value of the wrong kind with `bad_value` before it looks at any range |
| `safety.channel_limits` | the limits the device enforces regardless of what an agent asks for; each must name a declared channel and sit inside that channel's `range` |
| `safety.max_write_rate_hz` | a per-channel command rate in Hz (A-2); each must name a writable channel. Zero or an empty map means unlimited |
| `safety.destructive_requires_grant` | keep it `true`. A manifest with a destructive channel and this `false` is invalid |
| `safety.abort_supported` | declare honestly; the simulator always supports abort |
| `transport` | how the agent reached the device; not blank. The mock devices say `"mock"` |

A channel literal needs only `name`, `writable` and — for a writable
number channel — a `range`. `examples/devices/thermal-bath.json` and
`examples/devices/laser.json` are the crate's own mock bath and laser
written this way; start from one of them.

### `state` and `lag`

`state` maps a channel name to its initial value as plain JSON. Every key
must name a declared channel and every value must be finite and of the
channel's kind — the same rule a command obeys. A writable channel with a
bound left out of `state` starts **parked** at its park value (zero when
the bound contains zero, otherwise that bound's floor — the `range`, or the
`channel_limits` entry where there is no range; a `bool`/`text` channel at
the `park` it declares); any other channel left out reads `null` until it
is written.

Each `lag` entry says that `actual` relaxes toward `source` with time
constant `tau_s` seconds whenever the lab's clock is stepped: after
`tau_s` the channel has covered about 63 % of the gap. Both ends must be
declared `number` channels and `tau_s` a finite positive number. Nothing
moves until the clock is stepped, so a written setpoint is visible at
once but the quantity it drives only follows when time passes.

Unknown fields anywhere in the file, a key that appears twice, or a value
JSON cannot express are refused rather than ignored.

### Validate it, then drive it

Nothing is served before the manifest passes `validate()` and the state
and lag pairs are checked. The loader is the CLI's `--device` flag (one
lab per command; several files are several devices):

```bash
cargo run -p quilt-mhs-cli -- --device stirrer.json discover
cargo run -p quilt-mhs-cli -- --device stirrer.json write stirrer-01 rpm.target 600
cargo run -p quilt-mhs-cli -- --device stirrer.json write stirrer-01 rpm.target 2000
cargo run -p quilt-mhs-cli -- --device stirrer.json conformance
```

```text
["stirrer-01"]
{"device":"stirrer-01","channel":"rpm.target","value":600,"t":0.0}
{"error":{"kind":"safety_violation","message":"safety violation on stirrer-01:rpm.target: value Int(2000) outside declared range (0.0, 1500.0)"}}
17 checks: 14 passed, 0 failed, 3 skipped
```

The three skips are honest: one file is one device (nothing to write
alongside it), the stirrer has no destructive channel and no write-rate
limit. The same lab is served to other languages and to agents with
`--device stirrer.json serve` and `--device stirrer.json mcp`.

From Rust, `load_device` builds one device and `load_lab` a whole lab:

```rust
use quilt_mhs::mhs::file::load_lab;
use std::path::PathBuf;

fn main() -> Result<(), quilt_mhs::mhs::types::MhsError> {
    let lab = load_lab(&[PathBuf::from("stirrer.json")])?;
    let _ = lab;
    Ok(())
}
```

### Run a scenario against it

A scenario file names the transport it runs on, and today that is `mock`
(the six-device lab) or `quilt_demo` (the demo quilt sheet) — so the
CLI's `run` cannot target a lab loaded from your file. From Rust it can:
load the lab, load the scenario, and hand the runner an adapter over your
lab. With `stirrer.json` above and this `stirrer_scenario.json`:

```json
{
  "$type": "Scenario",
  "name": "stirrer: spin up, check the envelope, abort",
  "transport": "mock",
  "steps": [
    { "op": "bind_device", "cell": "target", "device": "stirrer-01", "channel": "rpm.target" },
    { "op": "bind_device", "cell": "rpm",    "device": "stirrer-01", "channel": "rpm" },
    { "op": "effect", "cell": "target", "value": 2000, "expect": { "error": "safety_violation" } },
    { "op": "effect", "cell": "target", "value": 600 },
    { "op": "tick",   "dt": 1.5 },
    { "op": "view",   "cell": "rpm", "expect": { "near": [379.27, 0.01] } },
    { "op": "abort",  "device": "stirrer-01", "reason": "scenario complete" }
  ]
}
```

```rust
use quilt_mhs::mhs::file::load_lab;
use quilt_mhs::mhs::scenario;
use quilt_mhs::QuiltMhsAdapter;
use std::path::PathBuf;

fn main() -> Result<(), quilt_mhs::mhs::types::MhsError> {
    let lab = load_lab(&[PathBuf::from("stirrer.json")])?;
    let scenario = scenario::load(&PathBuf::from("stirrer_scenario.json"))?;
    let report = scenario::run(&mut QuiltMhsAdapter::new(lab), &scenario);
    println!("{report}");
    assert!(report.passed);
    Ok(())
}
```

The step with `"expect": {"error": "safety_violation"}` passes only because
the write of 2000 rpm is refused — a scenario states a refusal as a fact
worth testing. After one time constant the stirrer has covered about 63 %
of the way to 600 rpm, which is the 379.27 the last view expects. The
steps and expectations are documented in the module doc of
`quilt_mhs::mhs::scenario`.

## Recipe 2 — define a device in Rust

The same device, built in Rust, goes through exactly the same checks:
`SimDevice::new` validates the manifest and the state before anything
exists, and `with_lag` checks each link. Put it on a `Lab` with
`Lab::empty()` and `add_device`, and the whole crate can drive it.

```rust
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::conformance;
use quilt_mhs::mhs::sim::{Lab, SimDevice};
use quilt_mhs::mhs::types::*;
use std::collections::BTreeMap;

fn main() -> Result<(), MhsError> {
    let manifest = DeviceManifest {
        device_id: "stirrer-01".into(),
        model: "MockStirrer S1".into(),
        firmware: "1.0.0".into(),
        tags: vec!["Magnetic stirrer, 0 to 1500 rpm; above 1200 rpm a 1 L beaker climbs the walls.".into()],
        readable: vec![Channel {
            name: "rpm".into(), unit: Some("rpm".into()), writable: false,
            range: Some((0.0, 1500.0)), destructive: false, ..Default::default()
        }],
        writable: vec![Channel {
            name: "rpm.target".into(), unit: Some("rpm".into()), writable: true,
            range: Some((0.0, 1500.0)), destructive: false, ..Default::default()
        }],
        safety: SafetyEnvelope {
            channel_limits: BTreeMap::from([("rpm.target".to_string(), (0.0, 1500.0))]),
            max_write_rate_hz: BTreeMap::new(),
            destructive_requires_grant: true,
            abort_supported: true,
        },
        transport: "mock".into(),
    };
    let state = BTreeMap::from([
        ("rpm".to_string(), MhsValue::Float(0.0)),
        ("rpm.target".to_string(), MhsValue::Float(0.0)),
    ]);
    let stirrer = SimDevice::new(manifest, state)? // validates before serving
        .with_lag("rpm", "rpm.target", 1.5)?; // rpm follows its target, tau = 1.5 s
    let mut lab = Lab::empty();
    lab.add_device(stirrer)?;

    // Drive it like any transport: the trait, the adapter, the suite.
    lab.write(&"stirrer-01".to_string(), "rpm.target", MhsValue::Float(600.0))?;
    lab.tick(1.5)?;
    let rpm = lab.read(&"stirrer-01".to_string(), "rpm")?.value;
    println!("after one time constant: {rpm:?}"); // about 63 % of the way to 600
    let results = conformance::run_conformance(&mut lab);
    println!("{}", conformance::report(&results));
    Ok(())
}
```

`cargo run -p quilt-mhs --example define_a_device` runs a longer tour
of this recipe: the same device built in Rust and from a JSON string, on
an empty `Lab`.

`Lab::from_devices(vec![..])` builds the whole set at once;
`add_device` refuses a second device with the same `device_id`. A
`SimDevice` has no clock, grants or journal of its own — those belong to
the `Lab` that hosts it, which is why every device on a lab shares one
time base. `MockMHS` *is* a `Lab` (`MockMHS::new()` assembles the six
mock devices from their constructors in `mhs::mock`), so everything that
runs against a lab runs against the mock, and a test that outgrows the
six devices builds its own.

## What `validate()` refuses

`DeviceManifest::validate()` reports the first violation it finds, in
this order. Every rule below was provoked with a device file; the message
is what the CLI printed. The numbers are the order the rules were
*added*, not the order they run: rule 15 sits between 12 and 13 because
parking is the consequence of bounding, so it is checked as soon as every
bound is known to be well-formed.

| # | Rule | `ManifestError` | The message |
|---|---|---|---|
| 1 | `device_id` is not blank | `EmptyDeviceId` | `device_id is empty` |
| 2 | `transport` is not blank | `EmptyTransport` | `transport is empty` |
| 3 | no channel is listed twice in `readable`, or twice in `writable` | `DuplicateChannel` | `channel 'rpm' is listed twice` |
| 4 | no channel has a blank name | `EmptyChannelName` | `a channel has an empty name` |
| 5 | a channel in both lists agrees with itself on `range`, `kind` and `destructive` | `ReadWriteMismatch` | `channel 'rpm.target' is listed as readable and writable with disagreeing entries` |
| 6 | every `range` is `[lo, hi]` with finite bounds and `lo <= hi` | `BadRange` | `channel 'rpm.target' has malformed range (1500.0, 0.0)` |
| 7 | every `channel_limits` entry is well-formed in the same way | `BadLimit` | `channel 'rpm.target' has malformed limit (1500.0, 0.0)` |
| 8 | every `max_write_rate_hz` is finite and not negative (zero means unlimited) | `BadRateLimit` | `channel 'rpm.target' has malformed write rate -1 Hz` |
| 9 | every `channel_limits` key names a declared channel | `UnknownLimitChannel` | `channel_limits names 'rpm.targe', which no declared channel has` |
| 10 | every `max_write_rate_hz` key names a **writable** channel | `UnknownRateLimitChannel` | `max_write_rate_hz names 'rpm', which is not a writable channel` |
| 11 | no `range` or limit is declared on a `bool` or `text` channel | `UnrangedKind` | `channel 'label' is Text and cannot be ranged` |
| 12 | every writable channel with a numeric axis (`number`, or an `enum` index) has a `range` or a `channel_limits` entry | `UnenforcedWritable` | `writable channel 'rpm.target' has a numeric axis but neither a range nor a channel limit` |
| 15 | every writable channel has a value an estop may honestly leave it at: the bound supplies the floor (`range`, or the `channel_limits` entry where there is no range), a kind with no numeric axis must declare `park`, and a park the channel's own envelope would refuse — `range: [0, 10]` with `park: 9999.0`, or an enum floor that is not an exact index — is refused rather than truncated | `UnparkableWritable` | `writable Bool channel 'door.lock' has no park value its own envelope accepts (declare a park inside its range and limit, or bound the channel)` |
| 13 | no channel is `destructive` while `destructive_requires_grant` is `false` | `DestructiveUnguarded` | `destructive channel 'rpm.target' exists but destructive_requires_grant is false` |
| 14 | a channel's `channel_limits` entry sits inside its `range` | `LimitOutsideRange` | `channel 'rpm.target' declares a channel limit outside its range` |

Every rule above was provoked with a device file to produce its message.
Rule 12 bounds the **numeric axis** of an enum, which is its index. The
other spelling of an enum value — a name, written as `Str` — is checked
against the channel's kind and nothing else, because the manifest format
has no variant set to check it against (A-11): an enum channel declared
`range: [0, 3]` still accepts `Str("WRECK")`. A device that must take only
`low`/`med`/`high` enforces that itself; this envelope cannot, and does not
claim to. Rule 15 is the parking consequence of rules 12 and 14: a channel
bounded on either axis parks at that bound's floor, so no writable channel
survives an estop at a value a command write could not have put there.
One half of rules 6 and 7 — a non-finite bound — cannot be reached from
JSON (JSON has no spelling for NaN or infinity, so such a file fails to
parse before validation); it is reachable from Rust and covered there.

The loader adds three checks of its own, each refusing with `bad_value`:
a `state` key that names no declared channel (`state key 'rpm.targe' is
not a channel of stirrer-01`), a `state` value of the wrong kind
(`channel is Number, got Str("fast")`), and a lag pair that names no
channel or has a non-positive time constant (`lag.tau_s must be a finite
positive number, got 0`). An invalid manifest is refused with `transport`
(`invalid manifest: …`), and every error from a file carries its path.

## What conformance demands

`validate()` is about the manifest. The conformance suite
(`quilt-mhs conformance`, or `run_conformance(&mut lab)`) is about
behaviour, and it is honest about what it could not exercise. For a
device built on `SimDevice` every check passes by construction; what
varies is what the suite can reach:

- **At least one device with a non-destructive, writable `number` channel
  that declares a range or a limit.** Without one, C3 fails and the suite
  has nothing to probe.
- **A second device** for C11 (writing to one leaves the other
  untouched); one file is one device, so a single-device lab reports C11
  as skipped.
- **A `destructive` channel** for C14 (grant gating, and that a grant on
  one device never unlocks another's channel); without one it is skipped.
- **A `max_write_rate_hz` entry** for C15; without one it is skipped.
- **A plain writable channel without a rate limit** to exercise C7, C10
  and C12. A device whose *only* writable channel is rate-limited makes
  C7 skip (a program cannot be paced from outside the device) — and on a
  latching transport that skipped program then latches the device, so
  C12 and C15 fail for a reason that is not the device's. Give such a
  device a second writable channel.

The mock lab passes all seventeen checks; a lab loaded from
`examples/devices/thermal-bath.json` passes fourteen and skips three.
A skipped check is never a pass, and a report in which nothing ran is
not a pass either. Run the suite against a bench device or a simulator,
never a production machine: it aborts a device, runs a program that fails
midway and writes a destructive channel under a grant.

## The four mistakes worth naming twice

1. **Leaving `tags` out, or filling it with placeholders.** The press
   names natural-language tags as a core MHS artifact (F8); a manifest
   without them looks like a generic stub.
2. **Marking an irreversible channel `destructive: false`.** "1.0 is a
   hard close — samples may be crushed" belongs in `tags`, and the
   channel belongs behind a grant.
3. **Writing a `bool` or `enum` channel as a number.** A channel whose
   `unit` says `bool` but whose `kind` is the default `number` takes `0`
   and `1`, never `true`; say `"kind": "bool"` if you mean booleans. (The
   mock lab's `door.lock` and `plate.holder` are `number` channels for
   that reason — copy them knowingly.)
4. **Expecting an abort to un-park.** Clearing a latch is an operator
   action (`Lab::clear_abort`) and it leaves every channel where the abort
   parked it; a grant does not survive the clear either.
