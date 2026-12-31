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

- GitHub Actions CI: rustfmt, clippy `-D warnings`, tests on stable and
  on the MSRV, strict rustdoc.
- Tests pinning the envelope ordering, numeric type safety and non-finite
  tick refusal (`tests/devices.rs`).
- `docs/RUNNABLE-LAB-PLAN.md` — the 0.2 roadmap.

## [0.1.0] — 2026-08-27

Initial release: the two ports (`MhsClient`, `QuiltDeviceProfile`),
`MockMHS`, conformance suite C1–C9, inter-quilt federation, generated
JSON schemas.

[Unreleased]: https://github.com/SuperInstance/quilt-mhs/compare/v0.1.0...HEAD
