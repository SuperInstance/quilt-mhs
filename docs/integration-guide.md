# Integration Guide — wiring an MHS-shaped agent

**Audience:** an agent author wiring MHS into a tool-use loop. By the end
of this guide you will have a working `MockMHS` instance that your agent
code calls through the `MhsClient` trait — the same trait the controller
side uses — and you will know what to do with each refusal the device
hands back.

Everything here runs from Rust today. The MCP server and the CLI that
would let a non-Rust agent do the same are **planned for 0.2 — see
`docs/RUNNABLE-LAB-PLAN.md`** (Round 3); where this guide mentions them
it says so.

## 1. The shape of an MHS call from an agent

An agent reaches a device through the `MhsClient` trait. Mapped to the
announcement (F3, F9):

| Agent action | MHS surface | `MhsClient` method | Planned MCP tool (0.2) |
|---|---|---|---|
| Discover devices | device list (F7) | `discover` | `mhs_discover` |
| Read the reference file (F8) | manifest | `manifest` | `mhs_manifest` |
| Read a channel (F6) | `get temperature` | `read` | `mhs_read` |
| Write a channel (F6) | `set temperature` | `write` | `mhs_write` |
| Chain writes (F10) | code file | `run_program` | `mhs_run_program` |
| Abort (A-6) | estop | `abort` | `mhs_abort` |
| Hold interlock (A-7) | grant | `hold_grant` | `mhs_grant` |
| Release interlock (A-7) | release | `release_grant` | `mhs_release_grant` |
| Step the loop (A-8) | poll | `poll` | — (not in the planned tool list) |
| Dry-run a write | preflight | `preflight` (planned) | `mhs_preflight` |

The trait has six required methods (`discover`, `manifest`, `read`,
`write`, `run_program`, `abort`) and three defaults a transport may leave
unsupported (`hold_grant`, `release_grant`, `poll`). The tool names in
the last column are **ours, not Anthropic's** — the real SDK will name
its own — and the planned server generates its tool schemas from the
live manifest so the agent sees the envelope. (`examples/mcp_tool_use.json`
spells the tools `mhs.write` and the like; it predates that naming and
is rewritten in 0.2.)

## 2. A trace: `discover → manifest → bind → write → read → poll → abort`

```text
1. discover()                   -> [mock-arm-01, mock-incubator-01, mock-laser-01,
                                    mock-microscope-01, mock-plate-handler-01,
                                    mock-thermal-01]
2. manifest("mock-thermal-01")  -> DeviceManifest { readable: [bath.temperature],
                                    writable: [bath.setpoint, pump.duty],
                                    safety: SafetyEnvelope { channel_limits,
                                    max_write_rate_hz, ... } }
3. (in agent memory) bind a cell to channel "bath.setpoint" on that device
4. write("mock-thermal-01", "bath.setpoint", Float(65.0))
                                -> Sample { value: Float(65.0), t: 0.0 }
5. read ("mock-thermal-01", "bath.temperature")
                                -> Sample { value: Float(22.0),  t: 0.0 }
6. poll(1.0)                    -> 1.0  (advances machine time)
7. read ("mock-thermal-01", "bath.temperature")
                                -> Sample { value: Float(24.097), t: 1.0 }
8. (when done) abort("mock-thermal-01", "experiment complete")
                                -> AbortReceipt { latched: true }
```

Each step is one call; the agent's reasoning lives between them. The
bath is a first-order system with a 20-second time constant, so after
one second it has covered about 5 % of the gap between 22 °C and the
65 °C setpoint — the number in step 7 is what the mock really returns.
For chained, deterministic procedures, package the writes as a code file
(a list of `Command`s) and call `run_program` once — the device executes
the steps without per-step reasoning (F10). *A typed scenario file format
that replays a trace like this one is planned for 0.2 (the scenario
runner, Round 2).*

## 3. The error classes — and the recovery

The agent *must* handle these `MhsError` variants. The recovery is
mechanical, not "be polite":

| Error | When | Recovery |
|---|---|---|
| `MhsError::SafetyViolation` | the value is outside the device's declared envelope, or the write rate exceeds the channel's limit | **do NOT retry** with a clamped value; surface the rejection to the user, or revise the request to fit the envelope |
| `MhsError::GrantRequired` | the channel is `destructive: true` and no grant is held | `hold_grant(device, channel)` first, then re-issue the write; `release_grant` when the destructive sequence is complete |
| `MhsError::Aborted` | the device latched after an abort or a rejected program step | **refuse to write**; ask a human operator to call `clear_abort` (`MockMHS::clear_abort` or `QuiltDeviceProfile::clear_abort` — deliberately not on the trait; the real spec's surface is A-6, unverified) |
| `MhsError::BadValue` | the value has the wrong shape for the channel (`Str` on a number channel, `Float` on a boolean channel) or is NaN or infinite | do not retry; fix the value's shape — the channel's `kind` in the manifest says what it accepts (see `docs/ARCHITECTURE.md`, "Value kinds") |
| `MhsError::Unknown` | the device or channel does not exist (on `MockMHS` this also covers a channel that exists but is not writable) | re-read the manifest; the name is wrong |

`MockMHS` checks these in a fixed order — latched, channel, value shape,
range, interlock — so an out-of-range write to a destructive channel
comes back as `SafetyViolation`, not `GrantRequired`: do not go and fetch
a grant for a value that will be refused anyway.

A "helpful" transport that clamps out-of-range writes instead of
rejecting them is a **lying transport**. Conformance check C5 catches
it. Do not write one.

## 4. A complete working example

This compiles and runs against the mock lab as it ships:

```rust
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::mock::MockMHS;
use quilt_mhs::mhs::types::{MhsError, MhsValue};

fn main() {
    let bath = "mock-thermal-01".to_string();
    let mut mhs = MockMHS::new();
    let devices = mhs.discover().unwrap();
    println!("discovered {} devices", devices.len());
    let manifest = mhs.manifest(&bath).unwrap();
    println!("{} channels writable", manifest.writable.len());
    let _ = mhs.write(&bath, "bath.setpoint", MhsValue::Float(65.0)).unwrap();
    let sample = mhs.read(&bath, "bath.temperature").unwrap();
    println!("T = {:?}", sample.value);
    let _ = mhs.poll(1.0).unwrap();
    let sample = mhs.read(&bath, "bath.temperature").unwrap();
    println!("T after 1 s = {:?}", sample.value);

    // a destructive channel: refused without a grant, accepted with one
    let plate = "mock-plate-handler-01".to_string();
    let e = mhs.write(&plate, "pipette.volume_ul_target", MhsValue::Float(50.0)).unwrap_err();
    assert!(matches!(e, MhsError::GrantRequired(_)), "{e:?}");
    mhs.hold_grant(&plate, "pipette.volume_ul_target").unwrap();
    mhs.write(&plate, "pipette.volume_ul_target", MhsValue::Float(50.0)).unwrap();
    mhs.release_grant(&plate, "pipette.volume_ul_target").unwrap();
}
```

To move from `MockMHS` to the real spec, replace the `MockMHS::new()`
line with your own `MhsClient` implementation — one file that delegates
to the SDK and maps any vocabulary differences (`PORTING.md`,
"Swapping the transport when the real SDK lands"). The trait is the
same, the conformance suite runs unchanged, and the agent sees the same
verbs. If the official SDK is MCP-carried, the same `MhsClient` impl
speaks MCP tool-calls instead of SDK calls; the planned MCP server and
CLI (`docs/RUNNABLE-LAB-PLAN.md`, Round 3) are two more consumers of
this same trait, not new contracts.

## 5. When the spec actually lands

See `docs/diff-day-runbook.md` for the on-call checklist.

**The polyformalism promise:** the same MHS client trait, the same
5+1 quilt opcodes, the same `QuiltMhsAdapter` controller — they all work
unchanged when Anthropic ships the real spec. The blast radius is two
files, not one: the new `MhsClient` impl for the behavioral seam, and
`mhs/types.rs` for the vocabulary seam, followed by a regeneration of
`schemas/` if any type moved (`PORTING.md` names both seams).
