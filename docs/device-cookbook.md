# Device Cookbook — adding a new MHS-shaped device

**Audience:** a vendor porting a new instrument to MHS, or a contributor
adding a new mock device to `MockMHS`. By the end of this guide, you
will have a working `DeviceManifest` and the right `MhsClient` impl to
match. (A JSON device format and a builder that needs no Rust are planned
for 0.2 — see `docs/RUNNABLE-LAB-PLAN.md`, Round 2. Today the path is
the one below.)

## 1. Pick the device

Start from the F16 partner list in `MHS-SPEC-WATCH.md`:

> Genentech, UW Baker/Pinglay, CMU, HHMI Janelia, QuEra, Tetsuwan,
> AWS Strands Robots, Automata, Danaher, Doosan Robotics, MBF
> Bioscience (ScanImage), QIAGEN, Tecan, Universal Robots, Hugging
> Face LeRobot, Raspberry Pi Camera MHS Driver.

The list is named in the announcement. Pick one you know. Four mocks
were built this way: `mock_incubator` (Heracell-class), `mock_microscope`
(Ti2-E-class), `mock_plate_handler` (Tecan-Fluent-class) and `mock_laser`
(QuEra-class), all in `crates/quilt-mhs/src/mhs/mock.rs`.

## 2. Write the `DeviceManifest`

Use `examples/device-manifest.example.json` and
`examples/safety-envelope.example.json` as the JSON templates. The Rust
struct is `mhs::types::DeviceManifest`. Eight fields, all required:

```rust
DeviceManifest {
    device_id: "mock-incubator-01".into(),
    model:      "MockIncubator I1 (Heracell-class)".into(),
    firmware:   "0.1.0-mock".into(),
    tags:       vec![ /* 3-5 natural-language lines from the vendor manual */ ],
    readable:   vec![ /* Channel { name, unit, range, writable: false, destructive: false, kind, .. } */ ],
    writable:   vec![ /* Channel { name, unit, range, writable: true,  destructive: bool, kind, .. } */ ],
    safety:     SafetyEnvelope { channel_limits, max_write_rate_hz,
                                destructive_requires_grant, abort_supported },
    transport:  "mock".into(),   // "mock" or "quilt-sheet-inprocess" today; see below
}
```

`transport` names the mechanism the agent reached the device through.
Only `"mock"` and `"quilt-sheet-inprocess"` exist today; the wire
protocol, CLI and MCP server planned for 0.2 will add their own names.

**Tags are not optional.** The press explicitly names natural-language
tags as a core MHS artifact (F8). Use the vendor manual's own warnings:
*"Do not command >40 °C: HEPA gasket softens above 45 °C — irreversible."*

**Destructive channels are not optional either.** Anything that
cannot be undone by `abort` (door lock, gripper close, pump prime)
must be `destructive: true`. The default is `destructive_requires_grant:
true`; keep that, or document the override in `tags`.

**Say what shape the channel accepts.** `Channel::kind` is a
`ChannelKind` — `Number`, `Bool`, `Text` or `Enum` — and it defaults to
`Number`. The device refuses a value of the wrong shape with
`MhsError::BadValue` before it looks at any range (see
`docs/ARCHITECTURE.md`, "Value kinds"). The committed example manifest
predates the field and relies on the default; every channel in the mock
lab is a `Number` channel, including the ones whose `unit` says `bool`
or `enum` (`door.lock`, `plate.holder`), which are written as `0`/`1`/`2`.

## 3. Implement the `MhsClient` trait

Six methods are required; three have default implementations that
return `Err(MhsError::Transport(..))`:

| | Method | Purpose |
|---|---|---|
| required | `discover` | return `[device_id, ...]` |
| required | `manifest` | return the `DeviceManifest` |
| required | `read` | return `Sample { value, t }` — **pure**, no state change |
| required | `write` | return `Sample { value, t }` — enforce the safety envelope first |
| required | `run_program` | run the steps in order; stop at the first rejection and report it in the receipt |
| required | `abort` | latch the device; park ranged writable channels at their park value — zero if the range contains zero, else the range floor (C9, A-9); drop every grant on the device (A-13) |
| default | `hold_grant` / `release_grant` | interlock for destructive channels (A-7) |
| default | `poll` | advance the device control loop (A-8) |

If your device is read-only (a sensor), `write` returns
`MhsError::Unknown("device:channel")` — there is no `NotWritable`
variant; that is what the mock returns for a channel that is not in its
`writable` list. If it has no abort path, declare
`abort_supported: false` in the manifest and have `abort` return
`MhsError::Transport` saying so; the method is still required, and the
conformance checks that need it (C8, C9) are assumption-tagged (A-6,
A-9), so a real device without an abort fails only those. The
conformance suite will tell you which checks your device passes; see
step 4.

## 4. Run the conformance suite

```rust
use quilt_mhs::mhs::conformance::run_conformance;
let results = run_conformance(&mut my_device);
for r in &results {
    println!("{}: {} — {}", r.id, if r.passed {"OK"} else {"FAIL"}, r.detail);
}
```

The suite is `mhs::conformance`, identified on this branch as C1..C17;
that module is the source of truth for which checks exist, which carry
an assumption tag, and which may report that they were skipped because
the transport cannot exercise them. **C5 catches the "helpful clamping"
bug** where a transport silently clamps out-of-range writes; the suite
asserts the rejection *and* that the device's state did not change. C9
asserts `abort` parks writable channels at their park value (zero inside a symmetric range, else the range floor).

The day Anthropic ships the real spec, you write one `MhsClient` impl
and run this same suite. If it passes, the whole controller stack
keeps working unchanged.

## 5. Run the laws against your device

`tests/laws.rs` is pinned to `MockMHS`: its adapter helper constructs
`QuiltMhsAdapter<MockMHS>`. To check the same properties against your
device, build the adapter over your client and repeat the assertions:

```rust
use quilt_mhs::QuiltMhsAdapter;
let mut a = QuiltMhsAdapter::new(my_device);
// ... bind, link, effect, view, tick, forget ...
```

The 5+1+1 laws must not know your device exists. The laws are
properties of the **adapter** (BIND_idempotence, LINK_transitivity,
EFFECT_associativity, VIEW_purity, TICK_monotonicity,
super-relevance, FORGET_completeness). They hold on every
`MhsClient` impl because the adapter is the one that journals, not
the device.

## 6. Add a worked example

Pick one of `incubator_loop.json` / `microscope_scan.json` /
`plate_transfer.json` / `laser_lock.json` and edit it for your
device. The example must:

- be valid against the committed JSON schemas (`schemas/mhs-command.schema.json`),
- show at least one *rejection* (out-of-range write) so the safety
  story is visible,
- show at least one *destructive* write under a grant so the
  interlock story is visible,
- name only channels and devices that exist on `MockMHS` or your impl.

Replaying an example end to end is **planned for 0.2 — see
`docs/RUNNABLE-LAB-PLAN.md`** (the scenario runner, Round 2). Until then
the scenario files are vocabulary only: `tests/schemas.rs` checks that
every step is a well-formed `Command`, but nothing executes them.

## 7. The 4 common mistakes

1. **Forgetting `tags`.** The press named them; a manifest without
   them looks like a generic stub.
2. **Setting `destructive: false` on a `gripper.cmd` channel.** "1.0
   is a hard close — samples may be crushed. Treat as destructive."
3. **Returning the new value from `read`.** `read` is pure; it must
   not advance the device clock. The press implies this ("get
   temperature" is observation, not actuation).
4. **Implementing `write` as `&mut self + return self.write(...)`.**
   The conformance suite checks for atomicity: a rejected write
   leaves state unchanged. Split the *enforce* and *apply* steps, and
   check the value's shape (`ChannelKind`) and finiteness before the
   range — a range check only sees numbers.

## 8. The 4 patterns worth copying from the existing mocks

| Pattern | Where | Why |
|---|---|---|
| First-order relaxation | `MockMHS::tick` | simple, faithful to real dynamics, gives the agent a smooth TICK |
| Append-only journal | `MockMHS::journal` | TICK_monotonicity and VIEW_purity are observable from outside |
| Per-channel rate limit | `MockDevice::enforce` | F13 implied speeds/angles are constrained; unit Hz is A-2 |
| Destructive-grant + abort-park | `MockMHS::hold_grant` + `MockMHS::abort` | A-6 + A-7 + A-9, the core safety story |

One caution on the last row: `MockMHS::abort` does not clear the
transport's grant records, and the controller does not call
`release_grant` on the transport when a grant holder is forgotten. After
an operator calls `clear_abort`, a destructive channel on the mock is
writable again without a new grant. See `SECURITY.md` for the details.
