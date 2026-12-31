# Changelog

All notable changes to this project are documented here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the
project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

These changes are planned for release as **0.2.0 "The Runnable Lab"**.

### Fixed

- **Safety:** an abort could not park a writable channel with no numeric
  range, so an estop left a boolean enable live (`laser.enabled` stayed
  `true` while every ranged channel parked). Every writable channel parks
  now, and where the kind has no numeric axis the safe end is declared
  (`Channel.park`, `SheetRuntime::declare_park`) rather than guessed: a
  scram parks engaged and an enable parks off, and only the vendor knows
  which is which.
- **Safety:** the value an abort parked a channel at could sit outside the
  envelope that bound it. A declared `park` was never checked against its
  own channel's `range` or limit, so `range: [0, 10]` with `park: 9999.0`
  validated and an estop drove the mechanism past the bound a command write
  would have been refused for; a writable bounded only by `channel_limits`
  had no park at all and stayed live at its last commanded value through
  the whole teardown; and an enum floor that was not an exact index was
  truncated (`[0.5, 3.5]` parked `Int(0)`) or saturated (`[1e19, 2e19]`
  parked `Int(i64::MAX)`), below its own range. One rule covers all three:
  `DeviceManifest::park_of` names where each writable channel parks — zero
  inside its bound, else that bound's floor, the declared `park` where
  there is no numeric axis — and it answers nothing the channel's own
  envelope would refuse (an enum only at an exact in-range index).
  `validate()` rule 15 refuses a writable channel with no such value
  (`UnparkableWritable`), every park write goes through the same
  `envelope_allows` a command does, and conformance **C9** now probes the
  whole writable set instead of only the ranged part of it — which is how
  the limit-only case got past the first audit (`tests/red_team_adv2.rs`).
- **Safety:** `validate()` bounded writable `number` channels and left
  `enum` unbounded, so a mode channel accepted `Int(i64::MAX)` as an
  index. An enum index is the same numeric axis: rule 12 covers both, and
  rule 15 refuses any writable channel with no value an abort could
  honestly leave it at (see the park rule above).
- **Safety:** FORGET failed OPEN. A transport that died between the grant
  release and the abort left the device unlatched and un-parked while the
  adapter still reported the grant: now the device is recorded as
  unknown-state (`QuiltMhsAdapter::faults`), the grant record goes with the
  release that really happened, and every path that could drive the device
  refuses it until `reconcile` stops it for real.
- **Safety:** a FORGET that failed mid-teardown had already destroyed the
  cell's links, because the link removal ran before the transport was
  asked to stop the device. The cell survived the error connected in the
  operator's books and disconnected in the fabric, and its retry reported
  a smaller job than the first attempt. The links come off **after** the
  transport confirms, so a failed FORGET leaves the cell whole and the
  retry is the same call with the same receipt.
- **Safety:** the wire server answered malformed notifications with a null
  id, which desyncs a stop-and-wait client for the rest of the session.
  A line whose id is null or absent is never answered, however broken it
  is; only the framing failures from which no id could be read still draw
  the documented one-line error.
- An integer beyond `i64` silently became a float (`18446744073709551615`
  → `1.8446744073709552e19`), so the value, its spelling and every range
  check that followed were about a number nobody sent. It is refused by
  name instead.
- `Channel::park_as_value` returned `Float(0.0)` for a ranged enum — a
  value no command could ever write to that channel; it returns the `Int`
  index now, the shape an abort stores.
- Doubles drifted by one ulp across the wire (serde_json's default
  parser); parsing is exact now, which also covers device files and
  scenario numbers.
- A device file could repeat a key inside `state`, `channel_limits` or
  `max_write_rate_hz` and the last value silently won.
- `WireClient` buffered a response line without bound; it stops at
  `MAX_LINE_BYTES` now.
- `QuiltDeviceProfile`'s clock could overflow to infinity; the simulator
  could store `inf` from absurd disturbed inputs.
- `effect` snapshotted every local cell per call; it keeps an undo log of
  the cells it touched instead.
- `main` had four failing tests after the Phase 215 merge (three in
  `tests/devices.rs`, one in `tests/schemas.rs`); all green again.
- **Safety:** numeric channels (any channel declaring a range or a
  limit) now reject non-numeric values with `MhsError::BadValue`. Before,
  a `Str("hot")` write to `bath.setpoint` was accepted and stored.
- **Safety:** `Float(NaN)` and infinite values are rejected on write.
- **Safety:** the envelope is checked **before** the interlock grant. An
  over-range write to a destructive channel is a `SafetyViolation`, not a
  `GrantRequired`, so agents are not sent to fetch a grant for a value
  that would be refused anyway.
- **Safety:** every clock (`MockMHS::tick`, `QuiltMhsAdapter::tick`,
  `SheetRuntime::tick`) refuses non-finite `dt`; NaN used to poison the
  clock permanently.
- Abort parks every writable channel, not only those with a numeric value
  already in state — the bound it parks against is the `range`, or the
  limit in `channel_limits` where there is no range.
- **Safety (adversarial review):** EFFECT through a link cycle
  (`a → b → a`) recursed until the stack overflowed; it now visits each
  cell once per call.
- **Safety:** an abort used to park symmetric-range mechanisms at their
  NEGATIVE limit (an estop commanded the arm joint to −90°). Channels
  now have a park value — zero when their bound contains zero, otherwise
  that bound's floor.
- **Safety:** FORGET released grants only in the controller's
  bookkeeping; the transport kept them, so after an operator cleared the
  latch a destructive write was accepted with no new grant. FORGET now
  releases at the transport before aborting, an abort drops every grant
  on the device, a grant cannot be taken while latched, and
  `clear_abort` is a full reset of the interlocks.
- **Safety:** a transport error during FORGET's teardown left the grant
  records half-updated so a retry reported success without tearing
  anything down; the transport is now told before the bookkeeping changes.
- **Safety:** two `poll(f64::MAX)` steps took the clock to infinity, where
  `inf − inf` is NaN and the write-rate limiter silently switched off. A
  step whose sum is not finite is refused.
- **Safety:** the mock's write-rate limiter exempted elapsed time zero, so
  any burst at one instant passed. It is strict.
- **Safety:** a rejected chain EFFECT left upstream local cells holding
  the refused value; local cells are restored on failure.
- **Safety:** integer range checks are exact (`i128`), so `Int(2^53+1)`
  can no longer round onto a `2^53` ceiling.
- `QuiltDeviceProfile`: a rejected program step latches the sheet (it did
  not); abort is first-out; the contract range is checked before the
  interlock; `SheetRuntime::set` applies the contract to any value kind.
- `QuiltMhsAdapter::tick` no longer advances the quilt clock when the
  transport refused the step.
- `bind_to_device` refuses to replace a live cell and refuses a manifest
  that fails validation; `grant` requires a live cell as holder.

### Changed

- `cargo fmt` applied to the whole crate; formatting is enforced in CI.
- The unused `http-transport` and `async-federation` features and their
  dependencies (`ureq`, `tokio`, and the TLS tree they pulled in) are
  removed. No code used them. Transports return in 0.2 as the wire
  protocol and MCP server.
- Workspace metadata: `rust-version = "1.75"`, keywords, categories,
  readme and documentation links.
- `#![forbid(unsafe_code)]`.

### Added

- `Channel.park` — the value an abort leaves a channel at, for the kinds
  with no numeric axis; `SheetRuntime::declare_park` on the substrate side.
- `ManifestError::UnparkableWritable` (rule 15) and the
  `QuiltMhsAdapter::faults` / `reconcile` pair, with `OpEvent::Fault` and
  `OpEvent::Reconciled` in the journal.
- `serve` and `mcp` validate every device a `--wire` transport names
  before serving it, and refuse to start if one publishes an invalid
  manifest.

- **`quilt-mhs` CLI** (crate `quilt-mhs-cli`): `discover`, `manifest`,
  `read`, `write`, `program`, `abort --reason`, `grant`, `release`,
  `preflight`, `tick`, `conformance`, `run <scenario>`, `serve` (the
  wire protocol over stdio, `--allow-faults` for fault injection) and
  `mcp`. Transport flags: `--mock` (default), `--device <spec.json>…`,
  `--wire <command>…` (speak the wire protocol to a subprocess). JSON
  output, JSON errors on stderr, exit 1 on a refused command.
- **MCP server** (`quilt_mhs::mcp`, A-17): Model Context Protocol over
  stdio. Ten tools (`mhs_discover`, `mhs_manifest`, `mhs_read`,
  `mhs_write`, `mhs_run_program`, `mhs_abort`, `mhs_grant`,
  `mhs_release_grant`, `mhs_preflight`, `mhs_poll`) with schemas
  generated from the argument structs and descriptions that state the
  no-retry rule. No fault-injection tool exists. The conformance report
  through MCP is identical to the direct one, in memory and over a pipe.
- **Preflight** (`MhsClient::preflight`, A-18): dry-run a write. The
  default decides from the manifest; `Lab` answers with its real
  envelope (latch, rate window and held grants included).
- **Audit log** (`quilt_mhs::audit`, feature `audit`): `AuditLog<C>`
  wraps any transport and records every call — fault injection included —
  in a SHA-256 hash chain with `verify()`, `verify_against(pinned_head)`,
  `to_jsonl()`/`from_jsonl()`. It proves content integrity and order;
  it cannot prove who issued a command or detect a truncated tail without
  a pinned head, and says so.
- `examples/python/mhs.py`: a pure-stdlib reference client for the wire
  protocol, with a demo against `quilt-mhs serve`.
- **Wire protocol** (`mhs::wire`, A-16): newline-delimited JSON
  request/response over any `Read`/`Write`. `WireServer` serves any
  transport over stdio; `WireClient` implements `MhsClient` over a
  stream, so any language that can read and write lines is a transport.
  Values are natural JSON and cross exactly (the crate enables
  serde_json's `float_roundtrip`; the default parser is off by one ulp);
  errors carry a stable `kind`, a `message` and the exact `MhsError`.
  Fault injection is served only by a server built `with_faults`. The
  conformance report over the wire is identical, check for check, to the
  direct one.
- **Simulator** (`mhs::sim`): `SimDevice` (validated manifest, state that
  must name real channels, first-order lag dynamics, park values, public
  `enforce`) hosted by a `Lab`. `MockMHS` is an alias for `Lab`;
  `MockMHS::new()` is still the six-device lab. Devices start parked.
- **Devices from JSON** (`mhs::file`): `DeviceSpec { manifest, state,
  lag }` with a validating loader that also refuses repeated keys — a
  vendor ports an instrument by writing JSON. Templates in
  `examples/devices/`.
- **Scenarios** (`mhs::scenario`): typed step files with expectations
  (`eq` / `near` / `gte` / `lte` / error kind) and a runner that names
  the first failing step. All eight example programs are rewritten
  against real channels and run and pass, including negative steps.
- `MhsClient::disturb` with an "unsupported" default (A-15);
  `MhsError` serde derives; schemas for `DeviceSpec`, `Scenario` and
  `WireError`.
- `DeviceManifest::validate()` and `ManifestError` (15 rules): unbounded
  numeric actuators, inverted or non-finite ranges and limits, limits
  naming no channel, ranges on bool/text channels, destructive channels
  without a grant requirement, limits outside their range, empty channel
  names, read/write entries that disagree.
- `ChannelKind` (number / bool / text / enum) on every channel; the
  device refuses a value of the wrong kind.
- `Channel::park_value()` — the value an abort parks a channel at.
- `MhsValue::from_json` / `to_json` — natural JSON ↔ `MhsValue`.
- `MhsError` is `#[non_exhaustive]`, derives `Eq`, converts from
  `std::io::Error` and `serde_json::Error`, and has `is_safety()`.
- Conformance suite C1..C17 with honest SKIPs: C10 real (bad program on a
  fresh device), C11 real (second device leaves the first untouched),
  C12 real (`accepted_steps` matches the steps that ran), C14 grant
  gating incl. same-device and cross-device isolation, C15 write-rate
  limit, C16 kind safety on every numeric channel, C17 non-finite tick.
  C5 and C16 sweep every writable channel; C2 validates every manifest.
  `all_pass()`, `report()`; a report in which nothing ran is not a pass.
  Three lying transports (clamping, string-accepting, NaN-tick-accepting)
  and a probe-only enforcer each fail the suite.
- `MockMHS::disturb()` — operator-side fault injection that bypasses the
  envelope on purpose and journals it (A-15).
- `tests/fault_injection.rs` (14) and `tests/red_team.rs` (36 adversarial
  tests, the 21 that found defects now pin the fixes).
- GitHub Actions CI: rustfmt, clippy `-D warnings`, tests on stable and
  on the MSRV, strict rustdoc.
- `docs/ARCHITECTURE.md`, `CONTRIBUTING.md`, `SECURITY.md`,
  `docs/RUNNABLE-LAB-PLAN.md`; truth pass over the cookbook, integration
  guide and diff-day runbook; `MHS-SPEC-WATCH.md` A-11..A-18.

## [0.1.0] — 2026-08-27

Initial release: the two ports (`MhsClient`, `QuiltDeviceProfile`),
`MockMHS`, conformance suite C1–C9, inter-quilt federation, generated
JSON schemas.

[Unreleased]: https://github.com/SuperInstance/quilt-mhs/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/SuperInstance/quilt-mhs/releases/tag/v0.1.0
