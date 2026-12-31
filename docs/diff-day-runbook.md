# Diff-Day Runbook — when the real MHS spec lands

**Audience:** the on-call engineer the day Anthropic publishes the
MHS spec / SDK / schema. This is a checklist, not a procedure. The
procedure lives in `MHS-SPEC-WATCH.md` §3; the runbook is what you
*do*, in order, in the first six hours.

## T+0 — freeze the repo

```bash
git tag -a pre-spec -m "Last commit before the real MHS spec"
git push origin pre-spec
```

Don't merge anything new until the diff lands. The blast radius is
small (`mhs/types.rs` + the new `MhsClient` impl), but the new
*types* may rename fields the controller side already uses.

## T+15m — walk the F-n table in MHS-SPEC-WATCH.md

Open `MHS-SPEC-WATCH.md` §1 (the F-n table). For each row, mark
`confirmed` / `corrected` / `new`. A `corrected` row means the press
got it wrong; a `new` row is a fact we missed entirely.

Pay special attention to:
- **F8 (reference file / manifest)** — the field set may differ.
- **F9 (3 control mechanisms)** — the names of MCP/CLI/code-files
  may shift.
- **F12 (QuEra 99.3%)** — note whether the real spec defines a
  benchmark or just cites the partner.
- **F19 (EU regulation)** — if real, `destructive_requires_grant`
  may be mandatory, not optional.

## T+1h — walk the A-n table

Each assumption in `MHS-SPEC-WATCH.md` §2 names the **exact code
that changes** when the guess is wrong. Walk them in order. For each:

1. Read the assumption.
2. Open the named file.
3. If the real spec contradicts the guess, edit the file.
4. Add a one-line comment citing the spec section.
5. Remove the `A-n` tag if the guess is now confirmed.

The A-n column is the **whole blast radius** of assumption
changes. If you touch any other file, you're doing more than
diff-day.

## T+3h — write the new MhsClient impl

Create `crates/quilt-mhs/src/mhs/official.rs` (feature-gated as
`mhs-official`). It should be ~200 lines: one `impl MhsClient for
OfficialClient`. Behind a Cargo feature so the build is unchanged for
everyone who doesn't enable it.

```rust
#[cfg(feature = "mhs-official")]
pub struct OfficialClient { /* whatever the SDK needs */ }

#[cfg(feature = "mhs-official")]
impl MhsClient for OfficialClient {
    // six required methods: discover, manifest, read, write,
    // run_program, abort — each delegates to the SDK
    // override the three defaults (hold_grant, release_grant, poll)
    // only where the SDK has the surface
}
```

The trait is the seam. The controller, the device profile, the
conformance suite, the laws, the federation — all unchanged.

## T+3h30m — run the conformance suite

```bash
cargo test --features mhs-official --test conformance
```

Green = real spec and our types agree. Red = real disagreements.
Compare against `MockMHS`:

```bash
cargo test --test conformance  # without the feature
```

`core_passes` should be identical. Assumption-flagged checks may
differ — that's expected; update the `A-n` tag to "confirmed by
real spec" or "wrong, fixed in commit XYZ". A check that reports it
was *skipped* (the transport cannot exercise it) is neither a pass
nor a failure: read its reason and decide whether the SDK needs a
new A-tag for the behavior it could not show.

## T+4h — regenerate the JSON schemas

```bash
cargo run --bin gen-schemas --features mhs-official
git diff schemas/
```

If the diff is empty, the field names match. If not, the **schema is
the public artifact**; the Rust types are the implementation. Update
the Rust types to match the schema, not vice versa.

## T+4h30m — run the laws test

```bash
cargo test --features mhs-official --test laws
```

The 5+1+1 laws must pass against the real spec too. They are
properties of the *adapter* (the BIND journal, the LINK closure,
the VIEW purity, the TICK monotonicity, the FORGET receipt), not of
the device. If a law fails, check first whether the transport broke a
guarantee the law assumes — reads are pure, `poll` only moves time
forward — before concluding that the adapter is wrong.

## T+5h — run the federation test

```bash
cargo test --features mhs-official --test federation
```

The federation test runs two `QuiltDeviceProfile`s against each other
through `FederationLink`. It does not touch the official client — the
device profile is its own transport — so it is a regression check that
the vocabulary changes in `mhs/types.rs` did not break the substrate
side, not a test of the new transport.

## T+6h — update the spec-watch + bump the crate

```bash
# Update each F-n row in MHS-SPEC-WATCH.md with the new fact
# Update each A-n row with confirmed/wrong status
# Bump the crate version per Semantic Versioning: a wrong A-n changes
# behavior, so it is at least a minor bump; only-additive changes are a
# patch. Read the current version from Cargo.toml; do not hardcode one.
git add -A
git commit -m "Adapt to the published MHS specification

Walk every F-n and A-n row in MHS-SPEC-WATCH.md, add the mhs-official
feature and its MhsClient impl, reconcile mhs/types.rs with the official
schema, regenerate schemas/, bump the crate. Full test suite green."
git tag -a v<new-version>
git push origin main --tags
```

Do not put a test count in the commit message; it is stale the moment
the next test lands. "Full test suite green" is the claim you can stand
behind.

## T+6h+1 — write a one-paragraph CHANGELOG entry

For each F-n that was corrected, one sentence. For each A-n that
was wrong, one sentence. For the new MhsClient impl, one sentence
pointing at the diff.

## Rollback plan

If anything goes wrong at any step:

```bash
git checkout pre-spec
```

The `pre-spec` tag is the rollback point. The repo runs unchanged on
`MockMHS` and the old types. The `mhs-official` feature is opt-in;
turning it off leaves the build working.

## The polyformalism promise

The seams are the trait and the types. The day the real spec lands,
**two source files change**: `mhs/official.rs` (the new `MhsClient` impl,
behind a feature flag) for the behavioral seam, and `mhs/types.rs` for
the vocabulary seam — field names reconciled with the official schema,
followed by `cargo run --bin gen-schemas` so `schemas/` matches. Every
other component — the controller, the device profile, the federation,
the conformance suite, the laws — runs unchanged.

That's what "real on every component" means: not that we wrote more
code, but that the existing code absorbed the real spec without any of
its components needing to know.
