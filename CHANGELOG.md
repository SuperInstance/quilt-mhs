# Changelog

All notable changes to this project are documented here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the
project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased] — 0.2.0 "The Runnable Lab"

### Fixed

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
- Abort parks every ranged writable channel, not only those with a
  numeric value already in state.
- **Safety (adversarial review):** EFFECT through a link cycle
  (`a → b → a`) recursed until the stack overflowed; it now visits each
  cell once per call.
- **Safety:** an abort used to park symmetric-range mechanisms at their
  NEGATIVE limit (an estop commanded the arm joint to −90°). Channels
  now have a park value — zero when the range contains zero, otherwise
  the range floor.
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

- `DeviceManifest::validate()` and `ManifestError` (14 rules): unbounded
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
  envelope on purpose and journals it (A-15). Also on `MhsClient` with an
  "unsupported" default.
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
