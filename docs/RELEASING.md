# Releasing quilt-mhs

Two crates leave this repository: the library `quilt-mhs` and the CLI
`quilt-mhs-cli`, which depends on the published library. They are
released together under one version number, **library first**. Nothing
below publishes anything by itself except the two commands marked
*publishes for real*.

## 1. Version and changelog

- The version is `[workspace.package] version` in the root `Cargo.toml`.
  The CLI's dependency on the library carries the same number
  (`version = "0.2.0"` in `crates/quilt-mhs-cli/Cargo.toml`); bump both
  together, or the CLI is published against an older library.
- `CHANGELOG.md` follows [Keep a Changelog](https://keepachangelog.com/):
  one `## [Unreleased]` section with `### Fixed`, `### Changed` and
  `### Added` in that order, nothing removed. At release, rename it to
  `## [0.2.0] — YYYY-MM-DD`, open a fresh empty `## [Unreleased]`, and add
  `[0.2.0]: https://github.com/SuperInstance/quilt-mhs/compare/v0.1.0...v0.2.0`.

## 2. Check, on a clean tree

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo doc -p quilt-mhs --no-deps --all-features --document-private-items

# The file list is the contract: library sources and examples, README.md
# and LICENSE, nothing from tests/ or src/bin/. Read it.
cargo package -p quilt-mhs --allow-dirty --list
cargo publish --dry-run -p quilt-mhs --allow-dirty

# The CLI cannot be packaged against the registry until the library is on
# it, so this dry run points its dependency at the checkout. The --config
# patch is for this dry run ONLY (see below).
cargo package -p quilt-mhs-cli --allow-dirty --list
cargo publish --dry-run -p quilt-mhs-cli --allow-dirty \
  --config "patch.crates-io.quilt-mhs.path='$(pwd)/crates/quilt-mhs'"
```

CI runs the four `cargo package`/`publish` commands on every pull request
and push to `main`. Expected warnings:

- `ignoring binary ... not included in the published package` — the point
  of the `include`/`exclude` lists.
- `only one of `license` or `license-file` is necessary` — both are set on
  purpose: `license` is the SPDX expression crates.io indexes,
  `license-file` ships the text from the repository root.
- `package ... in Cargo.lock is yanked` — **fix before publishing** with
  `cargo update -p <name>`, and commit the lock file.

**Never pass `--config patch...` to a real publish.** The lock file it
writes into the package names a local path; the real publish must resolve
the library from crates.io.

## 3. Publish, library first

*These two commands publish for real. They were not run while writing
this document.*

```sh
cargo publish -p quilt-mhs
# Once crates.io shows the new version, the plain dry run must pass with
# no patch:
cargo publish --dry-run -p quilt-mhs-cli
cargo publish -p quilt-mhs-cli
```

## 4. Tag

*Also not run while writing this document.* Tag the published commit on
`main`, after the release branch is merged:

```sh
git tag -a v0.2.0 -m "quilt-mhs 0.2.0 — The Runnable Lab"
git push origin main v0.2.0
```

The repository has no `v0.1.0` tag; the changelog's 0.1.0 links resolve
only once it is tagged at the 0.1.0 commit.

## 5. Bundle

`scripts/make-bundle.sh` writes `dist/quilt-mhs-<branch>.bundle`, one mbox
patch per commit in `dist/patches/`, a single-file patch and
`SHA256SUMS`, and prints how to apply them. Only committed history is
bundled; it warns when the tree is dirty.

## What CI proves, and what it does not

Proves, on every pull request and push to `main`: formatting; clippy with
`-D warnings`; the test suite on stable; the library's tests on the
minimum supported Rust (1.75); rustdoc with `-D warnings`; and that both
crates package and build from the packaged tree.

Does not prove: anything about real hardware (every test runs on the mock
lab or a JSON-described simulator); anything against the real MHS SDK,
which does not exist yet; that docs.rs builds the documentation (the
manifest asks docs.rs for `all-features`; CI only builds rustdoc
locally); or that the CLI passes on the MSRV (the CLI needs Rust 1.85 for
clap and is tested on stable only).
