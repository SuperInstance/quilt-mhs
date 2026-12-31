# Contributing to quilt-mhs

Thank you for helping. This file covers the toolchain, the commands CI
runs, five house rules, how to add a device, where adversarial tests go,
and what we expect from a commit. For how the pieces fit together read
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md); for porting a transport read
[PORTING.md](PORTING.md); for the command-line surface read
[docs/CLI.md](docs/CLI.md).

## Toolchain

- **Stable Rust**, with the `rustfmt` and `clippy` components. There is no
  `rust-toolchain` file; `rustup`'s default stable toolchain is what CI
  uses.
- **The library (`crates/quilt-mhs`) builds on Rust 1.75**, the workspace
  `rust-version`. Do not use language or library features newer than that
  in the library or its tests: CI builds and tests it on `1.75.0` as well
  as on stable.
- **The CLI (`crates/quilt-mhs-cli`) needs Rust 1.85**, and says so in
  its own `rust-version`. The reason is its one extra dependency: `clap`
  4.6 requires 1.85. The CLI is covered by the stable job only, so the
  MSRV promise is the library's alone — keep the library free of `clap`
  and of anything else that would raise its floor.

## Build, test, check

Run these from the repository root before every push. They are what
[`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs (CI sets
`RUSTFLAGS=-D warnings`, so a single compiler warning fails a job; the
`clippy` line below asks for the same locally):

```bash
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all --check
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --document-private-items
```

To check the library's MSRV locally — the library only, since the CLI
cannot build there:

```bash
cargo +1.75.0 test -p quilt-mhs --all-features
```

(`rustup toolchain install 1.75.0` first, if you do not have it.) The
whole suite takes well under a minute on a laptop; the two red-team files
spawn child processes and are the slowest part. CI additionally packages
both crates and runs `cargo publish --dry-run` against the packaged tree,
so a crate whose manifest cannot be published fails a job even though
every test passes — read the `publish` job in the workflow file, and
[docs/RELEASING.md](docs/RELEASING.md), when you touch a `Cargo.toml`.

## Five house rules

These are not style preferences. They are what keeps the crate honest
while the specification it targets does not exist yet, and what lets a
new transport or a real SDK drop in without touching anything above the
`MhsClient` seam.

### 1. Every guess about the MHS spec gets an A-n tag

The real Model Hardware Standard has no public specification yet
([MHS-SPEC-WATCH.md](MHS-SPEC-WATCH.md)). Anything in the code that
assumes how MHS works — a field name, an error shape, a policy such as
"forgetting the last grant aborts the device", a tool name on the MCP
server, the shape of a line on the wire — is a guess. Every guess gets a
row in the A-tag table of `MHS-SPEC-WATCH.md` that names **the exact code
that changes** if the guess is wrong, and the doc comment at the point of
use repeats the tag (`A-7`, `A-16`, ...). Press-sourced facts go in the
F-table with their source and date. Never present an assumption as a fact
in code, docs or commit messages.

### 2. A new transport must pass the conformance suite — and prove the suite can fail it

Any implementation of `MhsClient` (a real SDK adapter, the wire protocol,
the simulator, a device loaded from a file) must pass
`quilt_mhs::mhs::conformance::run_conformance`, with `core_passes`
returning `true`. `mhs::conformance` is the source of truth for which
checks exist; do not hardcode a count anywhere else.

Passing is not enough. In the same change, add a **lying-transport test**:
a wrapper around your transport that exhibits the failure you are most
likely to ship (clamping instead of rejecting, accepting writes after an
abort, echoing a value it did not store), and assert that the suite
*fails* it and names the check that fired. The pattern is
`tests/conformance.rs::conformance_catches_a_lying_transport`, where a
clamping client fails C5. If a check cannot run against your transport,
say so in its result with the reason; do not let it pass vacuously.

**A wrapper adds a differential proof.** A wrapper around a transport —
the wire client, the MCP server, the audit log, a logging proxy, anything
that claims to be transparent — must add a test asserting that the
conformance report through it is the report around it:

```rust
use quilt_mhs::audit::AuditLog;
use quilt_mhs::mhs::conformance::{report, run_conformance};
use quilt_mhs::MockMHS;

let direct = report(&run_conformance(&mut MockMHS::new()));
let wrapped = report(&run_conformance(&mut AuditLog::new(MockMHS::new())));
assert_eq!(wrapped, direct);
```

(with `AuditLog` standing in for the wrapper you are adding). The existing
proofs are in `tests/wire.rs`, `tests/mcp.rs` and `tests/audit.rs`
([PORTING.md](PORTING.md), "The differential proof"). A wrapper that
changes one detail string is a wrapper with behaviour of its own, and the
suite is how we find out.

### 3. Adversarial tests go in the red-team files

`tests/red_team.rs` (the core: the envelope, the rate limiter, the clock,
`disturb`, latch and grant interplay, `validate()`, the controller),
`tests/red_team_surfaces.rs` (the wire protocol, device files, the
scenario runner, the simulator, the examples) and
`tests/red_team_agent.rs` (the MCP server and client, the audit log, the
lab's exact preflight) are where probes written by someone who does not
believe a safety claim go. They use the **public API only**. A test whose name has no prefix pins behaviour that is correct
today — the evidence that the contract holds. A test prefixed `x_`
asserts the *correct* behaviour and **fails**: it is a defect, its
assertion message names the hazard in one sentence, and it is never
weakened to go green. When the defect is fixed, drop the prefix: the test
becomes the pin. (None is failing today; keep it that way or name the
defect.)

### 4. Schema changes require regenerating `schemas/`

The JSON Schemas under `schemas/` are generated from the Rust types in
`mhs::types`, `mhs::file`, `mhs::scenario` and `mhs::wire`, and are the
artifact non-Rust ports validate against. If you change one of those
types, run:

```bash
cargo run --bin gen-schemas
```

and commit the result. `tests/schemas.rs::committed_schemas_match_generated`
fails on any drift between the types and the committed files.

### 5. No `unsafe`, and no new dependencies without a discussion

`#![forbid(unsafe_code)]` in `src/lib.rs` is permanent. This is safety-
adjacent code; there is no performance problem here worth hand-rolled
memory.

The library's dependency tree is `serde`, `serde_json`, `schemars` and
`sha2` (behind the `audit` feature); the CLI adds `clap`. It is short on
purpose: every dependency is MSRV risk, supply-chain surface and review
burden — `clap` is the reason the CLI's MSRV is higher than the
library's. Before adding one, open an issue that says what you need, why
the standard library or an existing dependency cannot provide it, that it
builds on Rust 1.75 (for the library), and what it pulls in transitively.
Wait for agreement before sending the pull request. (Two features that
existed only to carry unused dependencies, `http-transport` and
`async-federation`, were removed for this reason.)

## Changing the envelope

The order in which a device checks a write — latched, channel exists and
is writable, value sane (finite, of the channel's kind), range/limit/rate,
interlock grant — is a contract, documented in
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and pinned by tests in
`tests/devices.rs` and `tests/preflight.rs`. If you need to change it,
change the doc comment on `SimDevice::enforce` (in `mhs::sim.rs`), the
architecture document and the pinning tests in the same commit, and say
in the commit body which recovery path for agents changes as a result.
The same order is written in three more places that must agree: the
`MhsClient` trait doc, the MCP server's tool descriptions
(`src/mcp/tools.rs`) and the README's safety table.

## Adding a device

A device no longer needs a change to the crate: write a JSON device spec
and the CLI, the MCP server, the adapter and the conformance suite can
drive it (`quilt-mhs --device my.json …`). Both paths — a JSON file and a
`SimDevice` built in Rust — are walked through, with the 14 rules
`validate()` enforces, in [docs/device-cookbook.md](docs/device-cookbook.md).

To add a device to the **built-in mock lab** (`MockMHS::new()`):

1. In [`crates/quilt-mhs/src/mhs/mock.rs`](crates/quilt-mhs/src/mhs/mock.rs),
   write `pub fn my_device() -> DeviceManifest` and
   `pub fn my_device_state() -> BTreeMap<String, MhsValue>`, modelled on
   `mock_thermal()` / `mock_thermal_state()`. Give every writable number
   channel a `range` or a channel limit, mark irreversible channels
   `destructive`, and write the vendor manual's own warnings into `tags`.
   Set `transport: "mock"` and choose a `device_id` no other mock uses.
2. Register it in `Lab::new` with `add_device(device(mock_device(),
   mock_device_state(), &[lag pairs]))`; a lag pair is
   `(lagging channel, source channel, tau in seconds)`, and an empty slice
   is a device with no dynamics. The lab's `debug_assert` refuses an
   invalid manifest, so the build tells you.
3. Add tests to `tests/devices.rs`: the manifest's shape, one in-range
   write, one out-of-range rejection, and the grant path if the device has
   a destructive channel.
4. If the device introduces a new behaviour, say so in its `tags`; if it
   introduces a new assumption about MHS, add the A-tag (rule 1). Add a
   scenario in `examples/` that drives it — a scenario that names a
   channel which does not exist fails in `tests/scenarios.rs`.

Runnable Rust examples live in `crates/quilt-mhs/examples/` (one per
surface; `cargo run -p quilt-mhs --example <name>`, see its `README.md`).
A new surface gets an example there in the same change, and a snippet in
a guide that duplicates one should point at it rather than drift from it.

## Commits and pull requests

- **Subject:** imperative, specific, under about 72 characters —
  `reject non-numeric writes on numeric channels`, not `fix safety` or
  `update code`.
- **Body:** explain the *why*. What was wrong, how a reader can see it
  was wrong (a failing test, a press source, an A-tag), and what else was
  considered. Reference `A-n` tags, F-table rows or plan items by name.
- **One behaviour change per commit** where practical. A formatting-only
  commit should contain nothing else.
- **Documentation is part of the change.** If your change makes a
  statement in the README, in a guide under `docs/` or in a module doc
  false, update it in the same PR; a sentence that is no longer true is
  worse than no sentence. Every command a document shows must have been
  run, and every Rust snippet in it must compile.
- **Pull requests:** describe the behaviour change in a sentence a
  safety engineer can check, list the commands you ran and their results,
  and call out anything that is still an assumption. If your change makes
  a statement in the README's "Honest status" section stale, update that
  section in the same PR; it is only useful while it is true.
- **CI must be green** — formatting, clippy, tests on stable and on
  1.75 (library), and rustdoc — before review starts. A red run on a file
  you did not touch is still a red run; say so in the PR rather than
  merging.

## Reporting problems

For bugs and proposals, open a GitHub issue with the command you ran,
what you expected, and what happened. For security concerns see
[SECURITY.md](SECURITY.md) instead of opening a public issue.
