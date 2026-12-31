# Security policy

## What this software is — and is not

`quilt-mhs` is an adapter between the quilt ecosystem and Anthropic's
Model Hardware Standard (MHS). The standard was announced on 2026-08-27 as
a research preview and has **no public specification or SDK yet**
([MHS-SPEC-WATCH.md](MHS-SPEC-WATCH.md)). Everything here runs in memory,
in one process, against mock devices; there is no network transport. The
safety behavior below is real and tested, but it is our reading of an
announcement, not a conformance claim against a published standard.

## Threat model, in plain language

The trust boundary is the **device**. An AI agent — or any other caller of
`MhsClient` — is untrusted: it may send values that are out of range, of
the wrong shape, not numbers at all, or writes to channels it has no
business touching. The device checks every write against the envelope its
manifest declares and rejects what it does not allow. The controller
(`QuiltMhsAdapter`) never pre-validates and never second-guesses a
rejection; "being polite" is not a safety mechanism.

A second, weaker boundary is the **transport**: a buggy implementation
could clamp instead of rejecting, or accept writes after an abort. The
conformance suite (`mhs::conformance`) exists to catch that, and includes
a test that a deliberately lying transport fails it.

## Guarantees

**A rejected write leaves the device unchanged.** Every write is checked
in a fixed order — latched, channel exists, channel writable, value sane,
range/limit/write-rate, interlock grant — before anything is stored
([docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)). The first failed check
decides the error: `Aborted`, `Unknown`, `BadValue`, `SafetyViolation` or
`GrantRequired`. Values of the wrong shape and non-finite numbers (NaN,
±∞) are refused before any range check, because a range check only sees
numbers. Every clock refuses a non-finite step.

**Abort latches, and only an operator unlatches.** After
`MhsClient::abort`, the device refuses every write until someone calls
`clear_abort` (`MockMHS::clear_abort` or `QuiltDeviceProfile::clear_abort`).
That method is deliberately **not** on the `MhsClient` trait, so an agent
working through the trait cannot clear its own abort. An agent *can*
cause an abort — by calling `abort`, by sending a program with a rejected
step on `MockMHS` or over a `FederationLink`, or by a controller
forgetting the last grant holder on a device — which is the safe
direction. On abort, ranged writable channels are parked at their park
value (assumption A-9): zero when the range contains zero — a joint
rests at 0°, it is not commanded to its negative limit — otherwise the
range floor. An abort also drops every grant on the device, and a grant
cannot be taken while the device is latched (A-13): interlocks are
re-earned after an operator clears the latch, never inherited through it.

**Grants are explicit, shared, and torn down by FORGET.** A channel marked
`destructive: true` cannot be written unless a grant is held for it
(assumption A-7). Grants are acquired with `hold_grant`, released with
`release_grant`, and do not expire. At the controller, several cells may
hold one grant; the holders are visible through
`QuiltMhsAdapter::interlocks()`, each is released independently by
`forget`, and forgetting the last holder aborts the device before the
adapter drops its record of the grant (assumption A-10 — our policy, not
MHS's). At the transport a grant is simply held or not held per
`(device, channel)`; the transport does not track holders, and a grant on
a channel that is not destructive has no effect.

**Grant teardown is end to end.** When the controller forgets the last
holder of a grant, it calls `release_grant` on the transport *before* it
aborts the device, and the abort drops every other grant on that device
at the transport too; the controller's `interlocks()` view is updated to
match. A transport error during that teardown leaves the grant records
intact so the FORGET can be retried. `clear_abort` is a full operator
reset of the interlocks on both `MockMHS` and `QuiltDeviceProfile`.

**The code is safe Rust.** `#![forbid(unsafe_code)]` is enforced at the
crate root. The dependency tree is `serde`, `serde_json` and `schemars`;
new dependencies require a discussion first
([CONTRIBUTING.md](CONTRIBUTING.md)).

## Scope limits — read these before relying on any of the above

- **Pre-spec.** Every MHS-specific behavior is tagged as an assumption
  (`A-n`) in `MHS-SPEC-WATCH.md`. The real specification may define
  different abort, grant or envelope semantics; the day it ships, the
  adapter is re-checked against it, not assumed compatible.
- **Not a certified safety function.** Nothing here has been assessed
  against a machinery-safety standard. The mock devices simulate physics
  with a first-order lag; no real hardware is driven.
- **EU Machinery Regulation.** Regulation (EU) 2023/1230 applies from
  2027-01-20 and covers AI-based safety functions; an MHS file that
  constrains a machine may count as a regulated safety component
  ([MHS-SPEC-WATCH.md](MHS-SPEC-WATCH.md), fact F19). A real deployment
  needs a real risk assessment. Treat any
  `schemas/mhs-safety-envelope.schema.json` artifact you ship as
  potentially conformity-relevant.
- **Single writer, synchronous.** The core is synchronous and federation
  is in-process behind a mutex. Concurrent writers, a read racing a
  write, and a write landing after an abort (TOCTOU) are **not modeled**.
  Ordering and lease semantics for concurrent writers get decided when a
  real transport lands, and pinned by a new conformance check.
- **No authentication or authorization, and no network.** "Operator"
  means "code holding the device handle": anyone with a `MockMHS` or
  `QuiltDeviceProfile` value can call `clear_abort`. `SheetRuntime` is
  public, so in-process code can set a cell directly; the envelope guards
  the MHS seam, not operator code. Nothing is encrypted or authenticated
  because nothing crosses a process boundary yet; the wire protocol, CLI
  and MCP server planned for 0.2 will need their own threat model.
- **Partial application of programs.** A rejected step stops a program
  and the receipt reports how many steps were accepted, but accepted
  steps stay applied. `MockMHS` and `FederationLink` then abort the
  device; `QuiltDeviceProfile::run_program` currently stops and reports
  without latching (a known gap).

## Reporting a vulnerability

Please do not open a public issue for a security problem.

- If private vulnerability reporting is enabled on this repository, use
  it: the repository's **Security** tab → **Report a vulnerability**.
- Otherwise, contact the maintainer through their GitHub profile.

Include the affected file or behavior, a minimal reproduction (a test is
ideal), and what you observed versus what you expected.
