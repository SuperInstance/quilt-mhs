# Contributing to quilt-mhs

Thank you for helping. This file covers the toolchain, the commands CI
runs, four house rules, how to add a mock device, and what we expect from
a commit. For how the pieces fit together read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md);
for porting a transport read [PORTING.md](PORTING.md).

## Toolchain

- **Stable Rust**, with the `rustfmt` and `clippy` components.
- The **minimum supported Rust version is 1.75** (`rust-version` in
  `Cargo.toml`). CI builds and tests on `1.75.0` as well as on stable, so
  do not use language or library features newer than that.
- There is no `rust-toolchain` file; `rustup`'s default stable toolchain is
  what CI uses.

## Build, test, check

Run these from the repository root before every push. They are exactly
what [`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs:

```bash
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all --check
RUSTDOCFLAGS=-D warnings cargo doc --workspace --no-deps --document-private-items
```

CI also sets `RUSTFLAGS=-D warnings`, so a single compiler warning fails
the build. To check the MSRV locally: `rustup toolchain install 1.75.0`
and `cargo +1.75.0 test --workspace`.

## Four house rules

These are not style preferences. They are what keeps the crate honest
while the specification it targets does not exist yet, and what lets a
new transport or a real SDK drop in without touching anything above the
`MhsClient` seam.

### 1. Every guess about the MHS spec gets an A-n tag

The real Model Hardware Standard has no public specification yet
([MHS-SPEC-WATCH.md](MHS-SPEC-WATCH.md)). Anything in the code that
assumes how MHS works — a field name, an error shape, a policy such as
"forgetting the last grant aborts the device" — is a guess. Every guess
gets a row in the A-tag table of `MHS-SPEC-WATCH.md` that names **the
exact code that changes** if the guess is wrong, and the doc comment at
the point of use repeats the tag (`A-7`, `A-9`, ...). Press-sourced facts
go in the F-table with their source and date. Never present an assumption
as a fact in code, docs or commit messages.

### 2. A new transport must pass the conformance suite — and prove the suite can fail it

Any implementation of `MhsClient` (a real SDK adapter, the wire protocol,
a simulator, a device loaded from a file) must pass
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

### 3. Schema changes require regenerating `schemas/`

The JSON Schemas under `schemas/` are generated from the Rust types in
`mhs::types` and are the artifact non-Rust ports validate against. If you
change a type there, run:

```bash
cargo run --bin gen-schemas
```

and commit the result. `tests/schemas.rs::committed_schemas_match_generated`
fails on any drift between the types and the committed files.

### 4. No `unsafe`, and no new dependencies without a discussion

`#![forbid(unsafe_code)]` in `src/lib.rs` is permanent. This is safety-
adjacent code; there is no performance problem here worth hand-rolled
memory.

The dependency tree is `serde`, `serde_json` and `schemars`, and it is
short on purpose: every dependency is MSRV risk, supply-chain surface and
review burden. Before adding one, open an issue that says what you need,
why the standard library or an existing dependency cannot provide it,
that it builds on Rust 1.75, and what it pulls in transitively. Wait for
agreement before sending the pull request. (Two features that existed only
to carry unused dependencies, `http-transport` and `async-federation`,
were removed for this reason.)

## Changing the envelope

The order in which a device checks a write — latched, channel exists,
channel writable, value sane, range/limit/rate, interlock grant — is a
contract, documented in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and
pinned by tests in `tests/devices.rs`. If you need to change it, change
the doc comment on `MockDevice::enforce`, the architecture document and
the pinning tests in the same commit, and say in the commit body which
recovery path for agents changes as a result.

## Adding a mock device

Today the mock lab lives in one file,
[`crates/quilt-mhs/src/mhs/mock.rs`](crates/quilt-mhs/src/mhs/mock.rs).
(The 0.2 plan replaces this with a `DeviceBuilder` and JSON device files;
until then, this is the path.)

1. Write `pub fn my_device() -> DeviceManifest` and
   `pub fn my_device_state() -> BTreeMap<String, MhsValue>`, modelled on
   `mock_arm()` / `mock_arm_state()`. Give every writable number channel a
   `range` or a channel limit, mark irreversible channels `destructive`,
   and write the vendor manual's own warnings into `tags`. Set
   `transport: "mock"` and choose a `device_id` no other mock uses.
   [docs/device-cookbook.md](docs/device-cookbook.md) walks through the
   manifest fields.
2. Register it in `MockMHS::new` with `add_device(manifest, state, lag)`.
   `lag` is the list of `(lagging_channel, source_channel, tau_seconds)`
   triples that give the device its first-order dynamics; pass an empty
   `Vec` for a device with none.
3. Add tests to `tests/devices.rs`: the manifest's shape, one in-range
   write, one out-of-range rejection, and the grant path if the device has
   a destructive channel.
4. If the device introduces a new behavior, say so in the manifest's
   `tags`; if it introduces a new assumption about MHS, add the A-tag
   (rule 1).

## Commits and pull requests

- **Subject:** imperative, specific, under about 72 characters —
  `reject non-numeric writes on numeric channels`, not `fix safety` or
  `update code`.
- **Body:** explain the *why*. What was wrong, how a reader can see it
  was wrong (a failing test, a press source, an A-tag), and what else was
  considered. Reference `A-n` tags, F-table rows or plan items by name.
- **One behavior change per commit** where practical. A formatting-only
  commit should contain nothing else.
- **Pull requests:** describe the behavior change in a sentence a
  safety engineer can check, list the commands you ran and their results,
  and call out anything that is still an assumption. If your change makes
  a statement in the README's "Honest status" section stale, update that
  section in the same PR; it is only useful while it is true.
- **CI must be green** — formatting, clippy, tests on stable and on
  1.75, and rustdoc — before review starts. A red run on a file you did
  not touch is still a red run; say so in the PR rather than merging.

## Reporting problems

For bugs and proposals, open a GitHub issue with the command you ran, what
you expected, and what happened. For security concerns see
[SECURITY.md](SECURITY.md) instead of opening a public issue.
