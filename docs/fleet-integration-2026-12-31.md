# Fleet × MHS integration — battle-test + adapter proofs (2026-12-31)

**Lane:** SuperInstance fleet integration/battle-test of `quilt-mhs`.
**Tags:** `[real]` = measured or executed this session on rustc 1.100.1; `[design]` = mapping
proposal, not yet agreed by the lineage; `[unverified]` = inherited claim kept as-is.
**Rule applied throughout:** map, don't merge (the account's convergence discipline).

---

## 0. Proofs-only rebase disclosure (2026-12-31, onto merged main `1ad65fda`)

This branch was rebased to a **proofs-only diff** against main after PR #3
(runnable-lab) merged. Everything below that describes the four drift fixes
(§1 table, §8) is **historical tape of the pre-rebase branch** — those fixes were
SUBSUMED by runnable-lab and DROPPED from this branch; the merged tree carries
them (grant-before-envelope order in `mhs/sim.rs`, QuEra laser tag, the plate
volume tick rewritten as echo/lag, and a fuller `$type` matcher in
`tests/schemas.rs`). KEPT: the four adapter proofs (`examples/fleet/` +
`tests/fleet_examples.rs`), this cross-examination, and the `$type` whitelist
addition `ProgramReceipt` + `SampleBatch` (made live: the example scan now also
walks `examples/fleet/` and strips the `$` doc namespace, the same rule
`tests/schemas.rs` applies). ADAPTED (same claims, new surface): strict-vocabulary
parses strip `$` fields; the perspect conformance proof respects C1–C17's honest
`skipped` state; the no-grant proof pins the now-unified latch. [real@rebase]

---

## 1. Battle-test results [real@take-time, on the pre-rebase branch]

Toolchain: rustc/cargo 1.100.1 (2026-11), clippy 1.100. No MSRV was declared on
`eb2ff39`; **rebase note: main declares `rust-version = "1.75"` since runnable-lab**
(`Cargo.toml:8`). [real@take-time + real@rebase]

| Suite | HEAD `eb2ff39` | After the four fixes | Notes on the failures |
|---|---|---|---|
| `tests/conformance.rs` | 3/3 ✅ | 3/3 ✅ | C1–C9 incl. the lying-transport differential |
| `tests/devices.rs` | 11/14 ❌ | 14/14 ✅ | 3 failures, all deterministic test↔code drift, toolchain-independent |
| `tests/federation.rs` | 5/5 ✅ | 5/5 ✅ | |
| `tests/laws.rs` | 11/11 ✅ | 11/11 ✅ | the 5+1+1 quilt laws (BIND/LINK/EFFECT/VIEW/TICK/FORGET + super-relevance) |
| `tests/schemas.rs` | 2/3 ❌ | 3/3 ✅ | Phase-215 examples carry `$type`s the matcher predates |
| **total** | **32/36** | **36/36** + 7 new fleet tests = **43/43** | |
| clippy | 1 warning (`unnecessary_unwrap`, `src/device/mod.rs:154`) | unchanged (deliberately not fixed — lint noise, not breakage) | |
| `cargo fmt --check` | fails repo-wide (12 files) | unchanged (deliberately not fixed — repo-wide reformat would drown the diff) | |
| README claim | "22 tests, zero warnings" | stale: 36 tests exist at HEAD; audit-conformance.md itself counted 23 | |

Nothing about the failures depended on rustc version — they would have been red on 12-21 too
(no CI). Each fix is its own commit with a justification in the PR body.

**Behavioral inconsistency found, NOT fixed:** `FederationLink::run_program` aborts+latches the
remote when a step is rejected, while `QuiltDeviceProfile::run_program` returns a
`completed:false` receipt without aborting (visible in `fleet_examples::
grid_poc_program_without_grant_reports_partial_application`, which asserts the non-latching
behavior). Their own integration guide lists "a program step rejected" under the `Aborted`
error class. The two PORT-1 impls disagreed on all-or-abort semantics;
`audit-conformance.md` already flagged this gap as missing C10. **Resolved on the
merged tree:** runnable-lab unified A-5 — `QuiltDeviceProfile::run_program` now
latches on a rejected step — and the rebased proof
(`grid_poc_program_without_grant_reports_partial_application`) pins exactly that.
[real@rebase]

## 2. MHS spec-watch status (as recorded by this repo) [unverified→real that it says this]

`MHS-SPEC-WATCH.md` (last updated 2026-08-27): Anthropic MHS announced 2026-08-27 as a
research preview to selected labs/manufacturers; **spec, SDK, schema, license, conformance
suite and governance are NOT public** (F17); open source planned, no date. 19 press-sourced
facts (F1–F19), 10 tagged assumptions (A-1…A-10), each naming the exact file that changes if
the guess is wrong; "diff-day" procedure in §3 + `docs/diff-day-runbook.md`. The repo runs
today only against `MockMHS`; `http-transport`/`async-federation` features are declared but
have no code consuming them [real: grep]. One briefing claim ("99.3% vs 58% vs custom
scripts") is explicitly kept as unsourced; 99.3% is QuEra's laser-lock recovery only.

## 3. Schema cross-examination vs our witness formats

Headline: **MHS adds NO hash chain** — `grep -i 'sha|hash|digest|sign'` over crates/, schemas/,
examples/ returns nothing structural [real]. All six artifacts are unsigned, identity-free JSON.
The convergence report's four chain encodings stay four; MHS is the *payload* our chains seal.
Headline 2: **MHS has no wall clock and no HLC** — `Sample.t` is device-local monotonic `f64`
seconds; no absolute-time field exists on any artifact. The family HLC reference stays
`csfl-sync` 0.3.0 (`csfl-hlc-kat/v1`, `wall:u64 = (physical_ms & 0x7FFF_FFFF_FFFF) << 16 |
logical`, node-id tiebreak). Headline 3: **no artifact identifies the program or the run** —
the receipt has no device id, no time, no digest (see pair 1).

### 3.1 `mhs-program-receipt` ↔ determinism-cert (in-toto v1) + fleet-evidence tape

| mhs-program-receipt | our carrier | verdict |
|---|---|---|
| `accepted_steps: u64` | none direct (we log per-step rc + tape seq range) | composes as a *claim*, not evidence |
| `completed: bool` | fleet-cell envelope `exit` + `status` | CONFLICT: lossy — exit≠0, abort, and refusal all collapse to `false`/`completed:true` vs rc=0 |
| `abort_reason: string\|null` | tape `measurement.note` | composes (free text) |
| (no device field!) | envelope `machine`/`box` | CONFLICT: a receipt cannot say which device it is about |
| (no time field!) | envelope `ts` (wall) + HLC in-band | CONFLICT: receipts are unorderable |
| (no digest of the program) | dcert `subject[{name,digest}]`, envelope `payload_sha256` | CONFLICT: two runs with identical steps are indistinguishable |

Clean composition [design]: their receipt is a legal in-toto **predicate** —
`Statement{_type: in-toto/v1, subject:[{digest: tape-head}], predicateType:
mhs/program-receipt, predicate: <their JSON verbatim>}` — exactly the slot determinism-cert
already uses (`https://superinstance.dev/attestation/determinism/v1`). Map only: never add
fields to their object; put identity in the statement's subject.

### 3.2 `mhs-telemetry-sample` ↔ box-state/v1 [real: 60 files mapped]

| box-state/v1 | mhs Sample | notes |
|---|---|---|
| `schema` | (dropped) | type lives in our envelope's `payload_schema` |
| `unix_ts` (wall, float s) | `t` (device-local) | CONFLICT: conventions differ; projection `t = unix_ts − t₀` used; origin dropped because edge clocks are legally skewed (uno-q2 −474.7 d, exp #8) |
| `load[3]` | `boxstate.load_{1,5,15}min` Float ×3 | CONFLICT: MhsValue is **scalar-only** — arrays must flatten to channels |
| `rails_uw{5}` | `rails.<rail>_uw` Float ×5 | same flattening |
| `thermals_mC{5×{temp,trip}}` | `thermals.<zone>.{temp,trip}_mC` ×10 | nested maps flatten; zone names need slug rule |
| `freqs_khz{4}` / `mem_*` / `swap_free_kib` | 1 channel each | clean |

Result: 1 snapshot = 25 Samples; census = 120 Samples / 60 snapshots, t strictly increasing
(dt 30.03–30.05 s) [real]. Duplication check: none — box-state is an event, not a chain.

### 3.3 `mhs-safety-envelope` ↔ uma-guard cliff semantics

| SafetyEnvelope | uma-guard (measured on this Thor) | verdict |
|---|---|---|
| `channel_limits{ch:[lo,hi]}` — **static** | `CliffModel{low 0.755, high 0.906}` × **live MemAvailable** | CONFLICT: the guard's limit moves with occupancy; MHS can only declare a worst-case floor |
| write → `SafetyViolation` | `Verdict::Refuse` | composes |
| (no degraded-accept state) | `Verdict::Throttle` | CONFLICT: binary enforce vs ternary accept/throttle/refuse; MHS error classes have no "yes-but-slow" |
| `max_write_rate_hz` | probe() cadence limits | clean |
| `destructive_requires_grant` | (n/a — uma-guard doesn't gate writes, it gates allocation) | neighbor, not duplicate |
| `abort_supported` + FORGET interlock | no hysteresis / no sticky state (measured) | NOTE: MHS's `latched` abort is deliberately sticky — opposite posture, both defensible |

Composition [design]: run `uma-guard probe` on a board → floor fractions ride the manifest
`tags[]` (the F8 natural-language channel is exactly for this) + a static worst-case
`channel_limits` entry for allocation-shaped channels.

### 3.4 `mhs-abort-receipt` ↔ witnessed-abort conventions (#13b/#15)

| AbortReceipt | our witnessed abort | verdict |
|---|---|---|
| `device` | `machine`/`box` on the tape line | clean |
| `reason` | `measurement.note` + exit code | composes (ours is richer: rc + per-step log) |
| `latched: bool` + operator `clear_abort` | STOP-file semantics: process ends, nothing latches | CONFLICT: MHS models a device that survives its own abort; our fleet aborts are process-death + evidence. `clear_abort` is off-trait (they know: A-6) |
| (no witness of the abort) | `record_sha256` + seq position | GAP, not conflict: receipt rides as payload of a lane/ops cell |

### 3.5 `mhs-device-manifest` ↔ fleet-cell `quilt-cell/v1` envelope

Orthogonal axes: manifest = *what a device can do* (capability, static, versionless); cell
envelope = *what happened once* (event, sealed). Cleanest mapping of the six:

| DeviceManifest field | fleet-cell envelope home |
|---|---|
| whole manifest | `payload` with `payload_schema: "mhs-device-manifest"`, `payload_sha256` pins it — **their manifest has no digest field; ours does; that is the bridge** |
| `device_id` | address namespace: `dev.uno-q2` ↔ cell `box.thor.state` — CONFLICT: both dotted; needs a namespacing rule (prefix `dev.` cells [design]) |
| `transport` | our `command`/`command_argv` (ssh-over-usb vs box-state json) |
| `tags[]` | no home — fleet evidence is terse prose; keep verbatim (F8 channel) |
| `safety.channel_limits` | no home in the event envelope; belongs in guard config (see 3.3) |

### 3.6 `mhs-command` ↔ fleet op records

`{device, channel, value}` = an *intent*; our envelope records an *execution* (`exit`, `ts`,
digest). Map 1:1 as payload of `command.submit`-style cells; no conflicts because neither
overreaches. NOTE: `MhsValue`'s externally-tagged serde encoding (`{"Float":65.0}`) is
unusual for a "simple primitives" spec — diff-day watch item if the real MHS spells values
plainly [design].

## 4. Duplication ledger [real]

| kind | count before | MHS adds | count after |
|---|---|---|---|
| hash-chain encodings | 4 (fleet-evidence, honest-core LCv0, plato-room, WDTH/v1) | 0 — unsigned artifacts | **4** |
| HLC implementations | 3 (+quilt-mesh neighbor #4) | 0 — device-local f64 only, no node id, cannot arbitrate cross-device order | **3 (+1 degenerate)** |
| timestamp conventions | wall `unix_ts` (box-state, tape ts token), HLC ms (csfl) | +1: device-local monotonic seconds (a 3rd convention, but the only *portable-across-reboot* one) | watch |
| conformance vocabularies | compat-contract golden vectors (quilt-core), tape verifiers ×3 | +1: C1–C9 behavioral checks — **vector-compatible, not vector-overlapping** (MHS conformance checks semantics, not bytes) | strengthens J-B |

## 5. Adapter proofs built (this branch)

| # | file(s) | proof | validation [real] |
|---|---|---|---|
| (a) | `examples/fleet/fleet-telemetry-boxstate-000.json`, `...-census.json` | box-state as an mhs-telemetry-sample producer on tonight's 60 real snapshots | `tests/fleet_examples.rs` — every element parses to `Sample`, schema field-parity vs `schemas/mhs-telemetry-sample.schema.json`, t monotonic, 120-sample census span matches wall span |
| (b) | `examples/fleet/fleet-device-manifest-uno-q2.json` | the UNO Q edge box as a DeviceManifest, measured facts only | parses + round-trips vs committed type; schema parity; tags carry QRB2210/2.016/844.8/−474.7/no-root/192.168.55.100 |
| (c) | `examples/fleet/fleet-command-run-start.json`, `fleet-program-boxstate-census.json`, `fleet-receipt-grid-poc-2026-12-30.json` | the 2026-12-30 grid-PoC run as command → code file → ProgramReceipt | LIVE cycle in `tests/fleet_examples.rs`: `QuiltDeviceProfile::run_program` on a thor-01-shaped sheet emits `ProgramReceipt` **equal** to the witnessed fixture; no-grant control stalls at step 2 with `GrantRequired` (partial application reported, never hidden) |
| (d) | `examples/fleet/fleet-device-manifest-perspect.json` | perspect-runtime as PORT 2 (runtime exposed AS an MHS device) | manifest parses; three LOOSE FITs recorded in tags; the same profile shape runs `run_conformance` clean on the merged C1–C17 suite — every check that runs passes, every skip is honest, ≥9 passes pinned |

## 6. Federation-fit analysis (honest) [design + real]

Their PORT-2 story (`QuiltDeviceProfile`, `FederationLink`) is the same shape as
perspect-runtime's dataflow: sources → united tick → tap window → graded render, exposed as
addressable resources. Where it **fits**: cell↔channel (BIND), sensor/IO kinds (readable/
`writable`), contract ranges (channel_limits), STOP (abort), interlocked retarget
(`tap.source_path` = destructive-ish grant). Where it is **loose**:
1. *Renders are not scalars.* MhsValue is scalar-only by explicit design decision (A-1
   least-commitment). A graded render must ride a side channel (digest/head) — which is a
   content-address with no schema slot (§3.5 bridge).
2. *Federation is in-process.* `FederationLink` is `Arc<Mutex<remote>>`; nothing crosses a
   wire, a clock boundary, or a re-ordering medium. Our fleet federation crosses a −474.7 d
   skew by construction (HLC unites it). The day their transport lands multi-host, `Sample.t`
   is not comparable across devices — the HLC projection belongs IN the schema (A-4 watch).
3. *run_program partial-application semantics disagree between their own two impls* (§1).
4. *No identity anywhere:* no device id on receipts, no digests, no signer slot. J-D
   (`signed-head/v1`) composes on top without touching their types.

## 7. Recommendations for the joint-lane brief (J-lanes, no edits to the brief file)

- **J-B (flagship)** — strengthened: MHS contributes a *conformance vocabulary* (C1–C9) that
  is differential-testable against our tape verifiers without adding a chain encoding; add
  quilt-mhs to the map as neighbor, not collision.
- **J-D** — strengthened: the absence of any signer/digest slot in the six MHS schemas is
  evidence for asking quilt *once* about a journal signer slot that MHS-receipt payloads would
  also fit.
- **J-A** — unchanged-to-slightly-stronger: `mhs-*` schema names are natural
  `payload_schema` values for fleet-cell kinds (box-state, energy-run fixtures already in the
  PoC).
- **§4 duplication map** — this file's §4 table is the quilt-mhs row (0 new chains, 0 new
  HLCs, +1 conformance vocabulary, +1 clock convention).

## 8. What we deliberately did NOT change (pre-rebase tape; see §0 for what the
rebase dropped)

- `src/` beyond the two mock fixes; no schema regen; no type changes; no dependency bumps
  (build was already clean on rustc 1.100.1); no repo-wide `cargo fmt`; no clippy fixes; no
  README rewrite (its "22 tests" staleness is recorded here instead); no touch to
  `Cargo.lock`, LICENSE, branches/other repos; no SSH to the running #15b board; nothing on
  the GPU. All behavior changes are confined to the four listed commits.
