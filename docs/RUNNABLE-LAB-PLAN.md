# The Runnable Lab — expansion plan (0.1 → 0.2)

**Thesis.** quilt-mhs is a well-seamed Rust crate with a conformance
suite. To be *widely useful* it has to become a **runnable,
agent-operable, any-language MHS lab**: a lab an agent author can point
Claude at today, a device vendor can port to without writing Rust, and a
safety engineer can audit — all against the announced MHS shape, with
every guess still tagged (A-n) in `MHS-SPEC-WATCH.md`.

The design rule does not change: **everything that can vary lives behind
the two ports** (`MhsClient`, `QuiltDeviceProfile`). Every item below is
either a new implementation of a port, a new consumer of one, or a
tightening of the contract between them.

## Where `main` was (honest baseline, 2026-12-31)

- 4 failing tests (3 device tests, 1 schema-example test); README claimed
  "22 tests, zero warnings". 1 compiler warning, 1 clippy warning.
- Safety gaps an auditor would find quickly:
  - a `Str("hot")` write to `bath.setpoint` was **accepted** (only numeric
    values were ever range-checked);
  - NaN / ∞ reached the clocks (`NaN <= 0.0` is false);
  - the interlock grant was checked **before** the envelope, so an
    over-range write to a destructive channel reported `GrantRequired`
    instead of `SafetyViolation`;
  - manifests were never validated;
  - conformance C10 ran against an already-latched device and C12 was a
    tautology.
- No way to operate anything from outside Rust. The announcement's three
  control mechanisms — MCP, CLI, code files — had no implementation. The
  8 "runnable" example programs were inert JSON naming channels that do
  not exist on any device.
- `ureq` + `tokio` (and their TLS dependency trees) were declared for
  transports that were never written.
- No CI, no CHANGELOG, no CONTRIBUTING, 127 formatting diffs.

## Rounds

Each round is built by a rotating team (role personas on disjoint
files), then attacked by a reviewer with a different background before
it lands. "Done" always means: `cargo test --all-features` green,
`cargo clippy --all-targets --all-features -- -D warnings` clean,
`cargo fmt --check` clean, `cargo doc` warning-free.

### Round 0 — Trustworthy baseline *(landed)*

**Status (2026-12-31): shipped.** The failing tests were fixed, the
envelope hardened, the crate formatted and CI added.

Fix the red, harden the envelope, format, add CI. The envelope is now
checked in a fixed order — latched → channel exists → value sane →
range/limit/rate → interlock — and that order is pinned by tests.

### Round 1 — Trustworthy core

**Status (2026-12-31): shipped.** `validate()` ended with fourteen rules
(the four listed here plus empty ids and names, duplicates, read/write
entries that disagree, limits and rates that name no channel, ranges on
channels that cannot be ranged, malformed rates and limits outside their
range); C10–C12 are real and C14–C17 exist; `tests/fault_injection.rs`
and `tests/red_team.rs` are in; the API hygiene items are in, with
`MhsError::is_safety()` added alongside.

| Item | What | Who |
|---|---|---|
| Manifest validation | `DeviceManifest::validate()` — every writable numeric channel has a range or limit; `lo <= hi`; no NaN; no duplicate channels; destructive channels only when grants are required; transport id is non-empty. The mock lab, the file loader and the builder all run it. | Rust maintainer |
| Real conformance | C10 runs against a fresh device; C12 checks `accepted_steps` against the real step count; C11 writes to a second device and proves the first is untouched; **new** C14 grant gating (refuse → grant → accept → release → refuse), C15 write-rate limit, C16 numeric channels refuse non-numeric values, C17 non-finite ticks are refused. | Safety engineer |
| Fault injection | `tests/fault_injection.rs` — wrong device, wrong channel, grant on a channel that is not destructive, cross-device grant confusion, write after abort, program that fails midway, replay of a rejected write. | Safety engineer |
| API hygiene | `#![deny(missing_docs)]`, docs on every public item, `MhsError` is `#[non_exhaustive]` (the real spec will add kinds), `From<serde_json::Error>`/`From<io::Error>`, `MhsValue::from_json`/`to_json` natural-JSON helpers. | Rust maintainer |
| Community health | CHANGELOG, CONTRIBUTING, SECURITY, architecture diagram. | Tech writer |

### Round 2 — Lab substrate

**Status (2026-12-31): shipped with deviations.**

- *Wire protocol* — shipped (A-16), proven by the differential test. **Deviation:** it has no `preflight` method (the module doc calls it planned for a later round), so a preflight asked over the wire is answered from the manifest by the trait's default rather than by the far device.
- *Simulator + file devices* — shipped: `SimDevice`, `Lab`, `DeviceSpec`, `load_device`, `load_lab`, with the duplicate-key refusal added. **Deviation:** there is no `DeviceBuilder`; the few-line API is `SimDevice::new(manifest, state)?.with_lag(actual, source, tau)?` on a `Lab::empty()`. The six mock devices are still assembled from their Rust constructors in `mhs::mock.rs`, on top of `SimDevice`; `MockMHS` is now an alias for `Lab`. `disturb` is journaled under its own entry, as planned.
- *Scenario runner* — shipped: typed steps, `eq` / `near` / `gte` / `lte` expectations and the `{"error": kind}` expectation for negative steps; all eight examples run and pass. **Deviation:** a file names its transport as `mock` or `quilt_demo` only, so the CLI's `run` cannot replay a file against a `--device` or `--wire` transport (the transport flags are refused with `run`); replaying the same file over the wire or against a real SDK is done from Rust with `scenario::run(&mut adapter, &scenario)` over any adapter.

| Item | What | Who |
|---|---|---|
| Wire protocol (`mhs::wire`) | Newline-delimited JSON request/response over any `Read`/`Write`. `WireClient` implements `MhsClient` on one end; `serve` drives any `MhsClient` on the other. This is how **any language becomes a transport** (a Python instrument driver reads lines, talks to its SDK, writes lines). Proven by a differential test: conformance results are byte-identical direct vs over-the-wire. | Protocol engineer |
| Simulator + file devices (`mhs::sim`, `mhs::file`) | The mock's envelope engine and first-order dynamics become a reusable `SimDevice`; `MockMHS` becomes the pre-built six-device lab on top of it; `DeviceBuilder` defines a device in a few lines; `load_device(path)` builds one from a JSON manifest + initial state — **a device vendor ports by writing JSON**. Operator-side `disturb()` injects physics (a lock break, a door opening) without asking the envelope, and journals it. | Lab integrator |
| Scenario runner (`mhs::scenario`) | A typed `Scenario` (bind / effect / view / tick / grant / program / disturb / expect / abort / forget steps) and `run_scenario(adapter, scenario) -> Report`. The 8 example programs are rewritten against **real channels** and become the executable cookbook. | DX engineer |

### Round 3 — Operable surfaces

**Status (2026-12-31): shipped with deviations.**

- *`quilt-mhs` CLI* — shipped with more than planned: `discover`, `manifest`, `read`, `write`, `program`, `abort`, `grant`, `release`, `preflight`, `tick`, `conformance`, `run`, `serve`, `mcp`, and the transport flags `--mock`, `--device <file>…`, `--wire <command>…`. **Deviation:** fault injection has no agent-facing command; it is switched on only for a wire server, with `serve --allow-faults`.
- *MCP server* — shipped (A-17) with ten tools: the nine listed here plus `mhs_poll`. The differential proof holds in memory and over a stdio transport. **Deviations:** the tool schemas are generated from the tools' argument structs, not from the live manifest — an agent reads the envelope by calling `mhs_manifest`, not from a schema; and `mhs_preflight`'s description says it is "answered from the manifest", which is true over the wire but not for a server built directly over a `Lab`, whose real envelope check sees the latch and the write-rate window. (The protocol was verified by driving it over stdio by hand; "Claude can drive the mock lab today" has not been exercised with the Claude Desktop client in this pass.)
- *Preflight* — shipped (A-18). **Deviation:** the default implementation decides from the manifest, but `Lab` overrides it with its real envelope check — a latched device answers `Aborted`, a rate-limited channel reports the rate window — so the answer depends on the transport behind the call.
- *Audit log* — shipped behind the `audit` feature: every call is recorded (fault injection included), chained with SHA-256, `verify()` detects a changed, removed or reordered record, and `verify_against(pinned_head)` detects a truncated tail once the head is pinned. The conformance report through the log is identical to the one around it.

| Item | What | Who |
|---|---|---|
| `quilt-mhs` CLI | `discover · manifest · read · write · program · abort · grant · preflight · conformance · run <scenario> · serve [--mock \| --device file…]`. Transport flag selects mock / wire subprocess. | DX engineer |
| MCP server (`mcp`) | JSON-RPC 2.0 over stdio (the MCP stdio transport). Tools: `mhs_discover`, `mhs_manifest`, `mhs_read`, `mhs_write`, `mhs_run_program`, `mhs_abort`, `mhs_grant`, `mhs_release_grant`, `mhs_preflight`. Tool schemas are generated from the live manifest so the agent sees the envelope. **Claude can drive the mock lab today.** | Agent-harness author |
| Preflight (`MhsClient::preflight`) | Dry-run: "would this write be accepted?" answered from the manifest without touching the device. Default impl for every transport. | Safety engineer |
| Audit log (`audit` feature) | `AuditLog<C>` wraps any `MhsClient`, records every call + outcome + device clock, chains records with SHA-256, `verify()` detects tampering or reordering. | Safety engineer |

### Round 4 — Polish

**Status (2026-12-31): partly shipped.**

- *Shipped:* the README rewrite (a quickstart that runs, "who is this
  for", the architecture diagram, the safety model in one screen);
  `docs/AGENT-GUIDE.md`; `docs/CLI.md`; the rewritten
  `docs/device-cookbook.md` and `docs/integration-guide.md`; `PORTING.md`'s
  "wire protocol as the universal port" and the three differential
  proofs; the A-11..A-18 rows in `MHS-SPEC-WATCH.md`.
- *Shipped in this pass by a parallel workstream:* runnable Rust
  examples for every surface under `crates/quilt-mhs/examples/` (they
  build and run; there is still no `DeviceBuilder` type — a device is
  built with `SimDevice::new(..).with_lag(..)`), a third red-team file,
  `tests/red_team_agent.rs`, for the agent-facing surfaces, and a publish
  dry-run job in the CI workflow (not run as part of the documentation
  pass, and not claimed as passing here).
- *Not shipped:* a telemetry `History`.

Device builder examples, telemetry `History`, Rust examples for every
surface, README rewrite (true quickstart that runs, "who is this for",
architecture diagram), `docs/AGENT-GUIDE.md`, `docs/DEVICE-COOKBOOK.md`,
`PORTING.md` (wire protocol as the universal port), `MHS-SPEC-WATCH.md`
(new A-tags for every new interpretation), `cargo publish --dry-run`.

## Interpretations added to the spec watch

None of the below is claimed as MHS fact; each is an interpretation of
the announced shape and is tagged in `MHS-SPEC-WATCH.md`:

- the **wire protocol** is our reading of "CLI / code files" as a
  process boundary — the CLI mechanism is a human-facing binary over the
  same messages;
- the **MCP tool names** are ours; the real SDK will name its own;
- **preflight** is a convenience over the published manifest, not an
  announced primitive;
- **disturb** (fault injection) is a simulator/operator affordance. It
  lives on `MhsClient` with a default of "unsupported" so the scenario
  runner can drive it through any transport, but with a strict policy:
  transports facing real hardware MUST NOT implement it, and no
  agent-facing surface (MCP tools, agent CLI commands) ever exposes it —
  physics does not ask the envelope for permission, so agents never get
  to pretend to be physics.
