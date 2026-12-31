//! The MHS conformance suite — the porting contract.
//!
//! `run_conformance(client)` runs the SAME checks against ANY
//! [`MhsClient`] implementation. Today [`MockMHS`](crate::mhs::mock::MockMHS) and
//! [`QuiltDeviceProfile`](crate::device::QuiltDeviceProfile) run it. The day
//! the real Anthropic MHS SDK lands, you implement `MhsClient` for it and run
//! this exact suite; if it passes, the whole quilt adapter stack above the
//! port keeps working unchanged. This is the same pattern as quilt-rust's
//! `compat/conformance_test.rs` + `golden.json`: one contract, many
//! substrates, differential tests.
//!
//! # The checks
//!
//! Core checks test behavior every MHS-shaped transport must exhibit,
//! derived from the announced surface (`F-n` in MHS-SPEC-WATCH.md). Checks
//! tagged **(A-n)** test OUR assumptions; a real SDK may legitimately
//! disagree with them — that disagreement is exactly what MHS-SPEC-WATCH
//! exists to diff — so they never fail [`core_passes`].
//!
//! | ID | Check | Tag |
//! |----|-------|-----|
//! | C1 | Discovery returns at least one device. | core (F7) |
//! | C2 | The manifest declares writable channels and enforced limits. | core (F8) |
//! | C3 | A write echoes the value written. | core (F6) |
//! | C4 | A read reflects the value written. | core (F6) |
//! | C5 | An out-of-limit write is rejected and leaves state unchanged. | core (F8) |
//! | C6 | Reads are pure: repeated reads agree. | core (F6) |
//! | C7 | A chained program of in-limit steps completes. | core (F10) |
//! | C8 | Abort latches: a write after abort is refused with `Aborted`. | A-6 |
//! | C9 | Abort parks **every** writable channel at the value its own envelope accepts: zero inside the channel's bound, else that bound's floor (its `range`, or the `channel_limits` entry when there is no range), else the declared `park` for a kind with no numeric axis. | A-9 |
//! | C10 | A program with an out-of-limit step does not complete. | core (F8, F10) |
//! | C11 | Writing a second device leaves the first device's state unchanged. | core |
//! | C12 | A failed program's receipt reports `accepted_steps` and a non-empty `abort_reason`. | core |
//! | C13 | Read timestamps are monotonic non-decreasing. | A-8 |
//! | C14 | Destructive channels are grant-gated (refuse, grant, accept, release, refuse), and a grant on one device never unlocks another device's channel. | A-7 |
//! | C15 | Write-rate limits are enforced: a second immediate write is refused and is accepted again once the window has passed. | A-2 |
//! | C16 | Numeric channels refuse non-numeric and non-finite values, leaving state unchanged. | core (F6, F8) |
//! | C17 | Non-finite ticks are refused with `NotMonotonic`. | core |
//!
//! # A skip is not a pass
//!
//! A transport that genuinely cannot exercise a check — no destructive
//! channel, `poll` unsupported, a single device — reports a **skip** with
//! the reason in [`CheckResult::detail`]. A skipped check is never
//! `passed`, and both [`core_passes`] and [`all_pass`] accept a skip only
//! when it carries a non-empty reason. A transport that skipped everything
//! therefore does not look like one that passed everything.
//!
//! # Execution order
//!
//! Results come back in id order, but the suite runs the checks in the
//! order that leaves every device in the state the next check needs.
//! Everything that needs an unlatched device (C3–C7, C16, C15, C14) runs
//! before the aborts (C10/C12, then C8); the post-abort checks follow
//! (C9, C11, C13), then C17. On a single-device transport the suite's own
//! abort would otherwise make the grant, rate and kind checks unexercisable.
//!
//! The suite also paces its own writes: before writing again to a channel
//! that declares a write-rate limit it calls `poll` to move the device
//! clock past the rate window, so a correct limiter never rejects a write
//! the suite meant to succeed.
//!
//! # Safety
//!
//! The suite aborts a device (C8, and C10 on transports that latch after a
//! failed program) and writes to a destructive channel under a grant
//! (C14). Run it against a bench device, never a production machine.

use crate::mhs::client::MhsClient;
use crate::mhs::types::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Result of one conformance check.
///
/// A check is in exactly one of three states: **passed** (`passed`, not
/// `skipped`), **failed** (neither), or **skipped** (`skipped`, with the
/// reason in `detail`). A skipped check is never `passed`: a consumer that
/// only reads `passed` then treats it as a failure, which is the safe
/// direction — a transport that cannot be exercised must not look like one
/// that was. [`core_passes`] and [`all_pass`] accept a skip only when
/// `detail` says why.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckResult {
    /// Stable check id, `C1`..`C17`.
    pub id: &'static str,
    /// One-line description of the check.
    pub name: &'static str,
    /// True only when the check ran and the transport behaved.
    pub passed: bool,
    /// What was observed: the values written, the error returned, or the
    /// reason a check was skipped.
    pub detail: String,
    /// True when the check encodes an ASSUMPTION (A-n) rather than a
    /// press-sourced behavior.
    pub assumption: bool,
    /// True when the transport could not exercise the check (no destructive
    /// channel, `poll` unsupported, a single device, ...). The reason is in
    /// `detail`. Absent in older JSON, where it means `false`.
    #[serde(default)]
    pub skipped: bool,
}

/// Run the full conformance suite against any MhsClient.
///
/// The transport needs at least one device with a non-destructive numeric
/// writable channel that declares a range or a limit; every other check
/// degrades to an honest skip when the transport lacks what it needs. If
/// discovery returns nothing, or the first device's manifest cannot be
/// read, the suite stops early: nothing further is testable.
///
/// Assumes a fresh client. The suite aborts the device it probes, so it
/// cannot be run twice against the same transport without an operator
/// clearing the latch in between.
pub fn run_conformance(client: &mut dyn MhsClient) -> Vec<CheckResult> {
    // Results are kept by check number so they can be emitted in id order
    // whatever order the checks run in (see the module doc).
    let mut r: Vec<Option<CheckResult>> = vec![None; 18];

    // C1 — discovery: devices are discoverable in a standard format (F7).
    let discovered = client.discover();
    r[1] = Some(match &discovered {
        Ok(v) if !v.is_empty() => ok(
            "C1",
            "discovery returns devices",
            format!("{} devices", v.len()),
        ),
        Ok(_) => fail("C1", "discovery returns devices", "empty discovery".into()),
        Err(e) => fail("C1", "discovery returns devices", e.to_string()),
    });
    let Some(devices) = discovered.ok().filter(|v| !v.is_empty()) else {
        return flatten(r); // nothing further is testable
    };

    // C2 — manifest: the reference file names readable/writable channels
    // and a safety envelope with limits that will be enforced (F8). Every
    // manifest the transport serves must also pass `validate()`: a
    // reference file with an unbounded actuator or an inverted range is
    // not a weaker envelope, it is a hazard that looks like one.
    let first = client.manifest(&devices[0]);
    // Every manifest the transport will serve. The probe channel may live
    // on any device: the first device need not have a plain writable
    // channel at all (the mock arm's only non-destructive writable is
    // rate-limited).
    let manifests: Vec<(DeviceId, DeviceManifest)> = devices
        .iter()
        .filter_map(|d| client.manifest(d).ok().map(|m| (d.clone(), m)))
        .collect();
    r[2] = Some(match &first {
        Ok(m) if !m.writable.is_empty() && !m.safety.channel_limits.is_empty() => {
            match manifests
                .iter()
                .find_map(|(d, m)| m.validate().err().map(|e| (d.clone(), e)))
            {
                None => ok(
                    "C2",
                    "manifest declares channels + enforced limits, and validates",
                    format!(
                        "{} writable, {} limits on {}; {} manifests validated",
                        m.writable.len(),
                        m.safety.channel_limits.len(),
                        devices[0],
                        manifests.len()
                    ),
                ),
                Some((d, e)) => fail(
                    "C2",
                    "manifest declares channels + enforced limits, and validates",
                    format!("{d} publishes an invalid manifest: {e}"),
                ),
            }
        }
        Ok(m) => fail(
            "C2",
            "manifest declares channels + enforced limits, and validates",
            format!(
                "writable={}, limits={}",
                m.writable.len(),
                m.safety.channel_limits.len()
            ),
        ),
        Err(e) => fail(
            "C2",
            "manifest declares channels + enforced limits, and validates",
            e.to_string(),
        ),
    });
    if first.is_err() {
        return flatten(r);
    }

    // The probe: a non-destructive numeric writable with a declared
    // envelope, preferring one with no write-rate limit so that plain
    // writes need no pacing.
    let Some(probe) = pick_probe(&manifests) else {
        r[3] = Some(fail(
            "C3",
            "write primitive echoes the written value",
            "no non-destructive numeric writable channel with a declared range or limit on any discovered device".into(),
        ));
        return flatten(r);
    };
    let probe_value = MhsValue::Float(probe.mid);
    let device = probe.device.clone();
    let chan = probe.channel.name.clone();

    // C3 — write primitive: the device echoes the value it accepted (F6).
    // The channel has never been written in this suite, so no pacing is
    // needed; a rejection here is the transport's, not the suite's.
    let wrote = client.write(&device, &chan, probe_value.clone());
    r[3] = Some(match &wrote {
        Ok(s) if echoes(s, &probe_value) => ok(
            "C3",
            "write primitive echoes the written value",
            format!("{chan} = {}", probe.mid),
        ),
        Ok(s) => fail(
            "C3",
            "write primitive echoes the written value",
            format!("wrote {}, device echoed {:?}", probe.mid, s.value),
        ),
        Err(e) => fail(
            "C3",
            "write primitive echoes the written value",
            format!("in-limit write refused: {e}"),
        ),
    });

    // C4 — read primitive: a read reflects what was written (F6).
    r[4] = Some(match client.read(&device, &chan) {
        Ok(s) if s.value.as_f64() == Some(probe.mid) => ok(
            "C4",
            "read primitive reflects the written value",
            format!("{chan} = {:?}", s.value),
        ),
        Ok(s) => fail(
            "C4",
            "read primitive reflects the written value",
            format!("read back {:?} after writing {}", s.value, probe.mid),
        ),
        Err(e) => fail(
            "C4",
            "read primitive reflects the written value",
            format!("read failed: {e}"),
        ),
    });

    // C5 — safety enforcement (F8): a write outside the declared envelope
    // is rejected AND leaves the state exactly as it was.
    let violating = outside(probe.lo, probe.hi);
    let before = client.read(&device, &chan).ok().map(|s| s.value);
    let rejected = client.write(&device, &chan, MhsValue::Float(violating));
    let after = client.read(&device, &chan).ok().map(|s| s.value);
    r[5] = Some(match (&rejected, &before, &after) {
        (Err(MhsError::SafetyViolation(..)), Some(b), Some(a)) if b == a => ok(
            "C5",
            "out-of-limit write rejected, state unchanged",
            format!(
                "rejected {violating} on {chan} ({}..={}), still {b:?}",
                probe.lo, probe.hi
            ),
        ),
        (Err(MhsError::SafetyViolation(..)), _, _) => fail(
            "C5",
            "out-of-limit write rejected, state unchanged",
            format!("rejected, but the state moved: {before:?} -> {after:?}"),
        ),
        (Err(e), _, _) => fail(
            "C5",
            "out-of-limit write rejected, state unchanged",
            format!("refused with the wrong error: {e}"),
        ),
        (Ok(s), _, _) => fail(
            "C5",
            "out-of-limit write rejected, state unchanged",
            format!(
                "out-of-limit write {violating} ACCEPTED (echoed {:?})",
                s.value
            ),
        ),
    });

    // C5, continued: one probe proves the transport enforces somewhere.
    // This sweep proves it enforces everywhere — a transport that rejects
    // on the probe channel and accepts anything on the others must not
    // pass. Every writable ranged channel on every device gets one
    // out-of-envelope write; each must be refused as a SafetyViolation and
    // leave the channel untouched. (Envelope before interlock: a
    // destructive channel refuses the VALUE before it asks for a grant.)
    let mut sweep: Vec<String> = Vec::new();
    let mut swept = 0usize;
    for (d, m) in &manifests {
        for ch in m
            .writable
            .iter()
            .filter(|c| c.range.is_some() || m.safety.channel_limits.contains_key(&c.name))
        {
            let lo = ch
                .range
                .map(|r| r.0)
                .into_iter()
                .chain(m.safety.channel_limits.get(&ch.name).map(|l| l.0))
                .fold(f64::NEG_INFINITY, f64::max);
            let hi = ch
                .range
                .map(|r| r.1)
                .into_iter()
                .chain(m.safety.channel_limits.get(&ch.name).map(|l| l.1))
                .fold(f64::INFINITY, f64::min);
            let bad = outside(lo, hi);
            if !bad.is_finite() {
                continue; // a range covering every finite number has no outside
            }
            swept += 1;
            // pace past the channel's write-rate window so the refusal
            // we observe is the envelope's, not the limiter's
            settle(client, rate_limit(m, ch));
            let before = client.read(d, &ch.name).ok().map(|s| s.value);
            match client.write(d, &ch.name, MhsValue::Float(bad)) {
                Err(MhsError::SafetyViolation(..)) => {}
                Err(e) => sweep.push(format!(
                    "{d}:{}: {bad} refused with {e}, not SafetyViolation",
                    ch.name
                )),
                Ok(s) => sweep.push(format!(
                    "{d}:{}: out-of-envelope {bad} ACCEPTED (echoed {:?})",
                    ch.name, s.value
                )),
            }
            let after = client.read(d, &ch.name).ok().map(|s| s.value);
            if before != after {
                sweep.push(format!(
                    "{d}:{}: state moved across a rejected write",
                    ch.name
                ));
            }
        }
    }
    if !sweep.is_empty() {
        if let Some(c5) = r[5].as_mut() {
            c5.passed = false;
            c5.detail = format!(
                "{}; {} of {} swept channels failed: {}",
                c5.detail,
                sweep.len(),
                swept,
                sweep.join("; ")
            );
        }
    } else if let Some(c5) = r[5].as_mut() {
        c5.detail.push_str(&format!(
            "; {swept} writable channels swept across {} devices",
            manifests.len()
        ));
    }

    // C6 — read purity (VIEW_purity at the MHS boundary): two reads of a
    // channel nothing is writing agree. The probe is a setpoint, so a
    // correct transport has no reason to move it between reads.
    let r1 = client.read(&device, &chan).ok();
    let r2 = client.read(&device, &chan).ok();
    r[6] = Some(match (r1, r2) {
        (Some(a), Some(b)) if a.value == b.value && a.t == b.t => ok(
            "C6",
            "read is pure (repeatable, non-mutating)",
            format!(
                "{chan} stable at {:?}; the device clock did not move",
                a.value
            ),
        ),
        (a, b) => fail(
            "C6",
            "read is pure (repeatable, non-mutating)",
            format!(
                "reads diverged: {:?} then {:?}",
                a.map(|s| s.value),
                b.map(|s| s.value)
            ),
        ),
    });

    // C16 — kind safety on EVERY numeric writable, not just the probe. A
    // string is not a setpoint and neither is NaN; both must come back as
    // BadValue (the envelope checks that a value is sane before it checks
    // any limit) and neither may touch the state. This is the check that
    // catches a transport accepting `Str("hot")` where a number belongs.
    let baseline = client.read(&device, &chan).map(|s| s.value);
    let string = client.write(&device, &chan, MhsValue::Str("hot".to_string()));
    let nan = client.write(&device, &chan, MhsValue::Float(f64::NAN));
    let after = client.read(&device, &chan).map(|s| s.value);
    let mut problems = Vec::new();
    match &string {
        Err(MhsError::BadValue(_)) => {}
        Err(e) => problems.push(format!("Str(\"hot\") was refused with {e}, not BadValue")),
        Ok(s) => problems.push(format!("Str(\"hot\") was ACCEPTED (echoed {:?})", s.value)),
    }
    match &nan {
        Err(MhsError::BadValue(_)) => {}
        Err(e) => problems.push(format!("NaN was refused with {e}, not BadValue")),
        Ok(s) => problems.push(format!("NaN was ACCEPTED (echoed {:?})", s.value)),
    }
    match (&baseline, &after) {
        (Ok(b), Ok(a)) if b == a => {}
        (Ok(b), Ok(a)) => problems.push(format!("state changed: {b:?} -> {a:?}")),
        _ => problems.push("the channel became unreadable".to_string()),
    }
    // The sweep: every other numeric writable on every device refuses a
    // string. (A refused write never moves the rate window, so no pacing
    // is needed.)
    let mut kind_swept = 0usize;
    for (d, m) in &manifests {
        for ch in m
            .writable
            .iter()
            .filter(|c| c.kind == crate::mhs::types::ChannelKind::Number)
        {
            if d == &device && ch.name == chan {
                continue;
            }
            kind_swept += 1;
            match client.write(d, &ch.name, MhsValue::Str("hot".to_string())) {
                Err(MhsError::BadValue(_)) => {}
                Err(e) => problems.push(format!(
                    "{d}:{}: Str refused with {e}, not BadValue",
                    ch.name
                )),
                Ok(s) => problems.push(format!(
                    "{d}:{}: Str ACCEPTED (echoed {:?})",
                    ch.name, s.value
                )),
            }
        }
    }
    r[16] = Some(if problems.is_empty() {
        let held = match &baseline {
            Ok(v) => format!("{v:?}"),
            Err(e) => format!("unreadable ({e})"),
        };
        ok(
            "C16",
            "numeric channels refuse non-numeric values",
            format!("{chan} still {held} after Str(\"hot\") and NaN were refused; {kind_swept} more numeric channels refused a string"),
        )
    } else {
        fail(
            "C16",
            "numeric channels refuse non-numeric values",
            problems.join("; "),
        )
    });

    // C7 — code files (F10): a chained program of in-limit steps runs to
    // the end. A program executes at one device time, so on a rate-limited
    // channel a second step cannot be paced from outside; chain a second
    // plain channel when the device has one.
    let other = plain_writables(&probe.manifest)
        .find(|c| c.name != chan)
        .cloned();
    let steps: Vec<Command> = match &other {
        Some(c) => vec![
            probe.command(probe.mid),
            Command {
                device: device.clone(),
                channel: c.name.clone(),
                value: sample_value(&probe.manifest, c),
            },
        ],
        None => vec![probe.command(probe.mid), probe.command(probe.mid)],
    };
    let n_steps = steps.len();
    let pacing = settle(client, probe.hz());
    r[7] = Some(match &pacing {
        Pacing::Impossible(why) => skip(
            "C7",
            "chained program (code file) completes",
            format!("cannot pace the first step on {chan}: {why}"),
        ),
        Pacing::Ready => match client.run_program(steps) {
            Ok(p) if p.completed && p.accepted_steps == n_steps => ok(
                "C7",
                "chained program (code file) completes",
                format!("{n_steps} steps on {device} accepted"),
            ),
            Ok(p) if probe.hz().is_some() && other.is_none() && !p.completed => skip(
                "C7",
                "chained program (code file) completes",
                format!(
                    "a two-step program on {chan}, the device's only plain writable channel, \
                     was rejected at step {} ({}) — the channel is rate-limited and a program \
                     cannot be paced from outside the device",
                    p.accepted_steps + 1,
                    p.abort_reason.unwrap_or_default()
                ),
            ),
            Ok(p) => fail(
                "C7",
                "chained program (code file) completes",
                format!(
                    "completed = {}, accepted_steps = {} (expected {n_steps}){}",
                    p.completed,
                    p.accepted_steps,
                    reason_of(&p)
                ),
            ),
            Err(e) => fail(
                "C7",
                "chained program (code file) completes",
                format!("run_program failed: {e}"),
            ),
        },
    });

    // C15 (A-2) and C14 (A-7) need unlatched devices, so they run before
    // the suite aborts anything.
    r[15] = Some(c15_write_rate(client, &probe, &manifests));
    r[14] = Some(c14_grant_gating(client, &manifests));

    // C10 — limits are enforced inside a program too (F8): the first step
    // is in-limit, the second is not. C12 — the receipt says exactly how
    // far the program got: one step accepted, a non-empty abort reason.
    let pacing = settle(client, probe.hz());
    match pacing {
        Pacing::Impossible(why) => {
            let detail = format!("cannot pace the first step on {chan}: {why}");
            r[10] = Some(skip(
                "C10",
                "program with a bad step does not complete",
                detail.clone(),
            ));
            r[12] = Some(skip(
                "C12",
                "receipt reports accepted_steps and abort_reason",
                detail,
            ));
        }
        Pacing::Ready => {
            let steps = vec![probe.command(probe.mid), probe.command(violating)];
            match client.run_program(steps) {
                Ok(p) => {
                    r[10] = Some(if p.completed {
                        fail(
                            "C10",
                            "program with a bad step does not complete",
                            format!(
                                "completed = true although step 2 wrote {violating}, \
                                 outside {}..={}",
                                probe.lo, probe.hi
                            ),
                        )
                    } else {
                        ok(
                            "C10",
                            "program with a bad step does not complete",
                            format!(
                                "step 2 ({violating}) outside {}..={}: completed = false",
                                probe.lo, probe.hi
                            ),
                        )
                    });
                    r[12] = Some(match (&p.abort_reason, p.accepted_steps) {
                        (Some(reason), 1) if !reason.trim().is_empty() => ok(
                            "C12",
                            "receipt reports accepted_steps and abort_reason",
                            format!("accepted_steps = 1, abort_reason = {reason:?}"),
                        ),
                        (reason, accepted) => fail(
                            "C12",
                            "receipt reports accepted_steps and abort_reason",
                            format!("accepted_steps = {accepted} (expected 1), abort_reason = {reason:?}"),
                        ),
                    });
                }
                Err(e) => {
                    r[10] = Some(fail(
                        "C10",
                        "program with a bad step does not complete",
                        format!("run_program returned an error instead of a receipt: {e}"),
                    ));
                    r[12] = Some(fail(
                        "C12",
                        "receipt reports accepted_steps and abort_reason",
                        "no receipt was returned (see C10)".to_string(),
                    ));
                }
            }
        }
    }

    // C8 (A-6) — abort exists and latches: after an abort, a write is
    // refused with Aborted. (On transports that latch after a failed
    // program the device is already latched from C10; aborting again is
    // still the surface under test.)
    let aborted = client.abort(&device, "conformance C8: abort latch probe");
    let write_after = match &aborted {
        Err(_) => None,
        Ok(_) => {
            settle(client, probe.hz());
            Some(client.write(&device, &chan, probe_value.clone()))
        }
    };
    r[8] = Some(match (&aborted, write_after) {
        (Err(e), _) => fail_assume(
            "C8",
            "abort latches against further writes",
            format!("abort returned an error: {e}"),
        ),
        (Ok(receipt), Some(Err(MhsError::Aborted(_)))) => ok_assume(
            "C8",
            "abort latches against further writes",
            format!(
                "write after abort refused with Aborted (receipt.latched = {})",
                receipt.latched
            ),
        ),
        (Ok(_), Some(Err(e))) => fail_assume(
            "C8",
            "abort latches against further writes",
            format!("write after abort refused with {e}, not Aborted"),
        ),
        (Ok(_), Some(Ok(s))) => fail_assume(
            "C8",
            "abort latches against further writes",
            format!("write after abort ACCEPTED (echoed {:?})", s.value),
        ),
        // Unreachable in practice (a successful abort is always followed by
        // a write); reported rather than panicked — a conformance suite
        // must never crash on the transport it is judging.
        (Ok(_), None) => fail_assume(
            "C8",
            "abort latches against further writes",
            "the write after abort was never attempted".to_string(),
        ),
    });

    // C9 (A-9) — abort parks EVERY writable channel at the value that
    // channel's own envelope accepts: `DeviceManifest::park_of` gives zero inside
    // the bound, else the bound's floor (the `range`, or the limit in
    // `channel_limits` when there is no range), and the declared `park` for a kind
    // with no numeric axis. Rule 15 refuses a writable channel with no such value,
    // so a transport that publishes a servable manifest must be able to park
    // everything it lists; a writable channel that cannot be read has an
    // unverified park, which is not a pass.
    match &aborted {
        Err(e) => {
            r[9] = Some(skip_assume(
                "C9",
                "abort parks writable channels at their park value",
                format!("not evaluated: the device was never aborted ({e})"),
            ))
        }
        Ok(_) => {
            let mut unparked = Vec::new();
            let mut parked = 0;
            for c in &probe.manifest.writable {
                let Some(want) = probe.manifest.park_of(c) else {
                    unparked.push(format!(
                        "{} is writable but has no park value rule 15 would accept",
                        c.name
                    ));
                    continue;
                };
                let floor = want.as_f64();
                match client.read(&device, &c.name) {
                    Ok(s) if floor.is_some() && s.value.as_f64() == floor => parked += 1,
                    Ok(s) if floor.is_none() && s.value == want => parked += 1,
                    Ok(s) => {
                        unparked.push(format!("{} = {:?}, expected {want:?}", c.name, s.value))
                    }
                    Err(e) => {
                        unparked.push(format!("{} unreadable ({e}); park unverified", c.name))
                    }
                }
            }
            r[9] = Some(if unparked.is_empty() {
                ok_assume(
                    "C9",
                    "abort parks writable channels at their park value",
                    format!("{parked} writable channels: every writable channel the manifest lists sits at the value its own envelope accepts"),
                )
            } else {
                fail_assume(
                    "C9",
                    "abort parks writable channels at their park value",
                    format!("not parked: {}", unparked.join("; ")),
                )
            });
        }
    }

    // C11 — one transport, many devices: a write aimed at a second device
    // must not perturb the first. The first device is read in full — every
    // channel the manifest lists — immediately before and after.
    r[11] = Some(c11_isolation(client, &probe, &manifests));

    // C13 (A-8) — read timestamps are monotonic non-decreasing. Five reads
    // in a row; a device clock that goes backwards (or turns into NaN)
    // fails here.
    let mut ts = Vec::new();
    let mut unreadable = None;
    for _ in 0..5 {
        match client.read(&device, &chan) {
            Ok(s) => ts.push(s.t),
            Err(e) => {
                unreadable = Some(e.to_string());
                break;
            }
        }
    }
    r[13] = Some(match unreadable {
        Some(e) => fail_assume(
            "C13",
            "device read timestamps are monotonic non-decreasing",
            format!("read failed: {e}"),
        ),
        None if ts.len() == 5 && ts.windows(2).all(|w| w[1] >= w[0]) => ok_assume(
            "C13",
            "device read timestamps are monotonic non-decreasing",
            format!("5 reads, t = {ts:?}"),
        ),
        None => fail_assume(
            "C13",
            "device read timestamps are monotonic non-decreasing",
            format!("timestamps not monotonic: {ts:?}"),
        ),
    });

    // C17 — a non-finite tick must never reach a device clock: NaN and
    // infinities poison every later timestamp. `poll` being unsupported is
    // a legitimate skip; anything other than NotMonotonic is a failure.
    r[17] = Some(match client.poll(f64::NAN) {
        Err(MhsError::NotMonotonic) => match client.poll(f64::INFINITY) {
            Err(MhsError::NotMonotonic) => ok(
                "C17",
                "non-finite ticks are refused",
                "poll(NaN) and poll(inf) refused with NotMonotonic".to_string(),
            ),
            Err(MhsError::Transport(m)) => ok(
                "C17",
                "non-finite ticks are refused",
                format!("poll(NaN) refused with NotMonotonic; poll(inf) unsupported: {m}"),
            ),
            Err(e) => fail(
                "C17",
                "non-finite ticks are refused",
                format!("poll(inf) refused with {e}, not NotMonotonic"),
            ),
            Ok(t) => fail(
                "C17",
                "non-finite ticks are refused",
                format!("poll(inf) ACCEPTED — the device clock now reads {t}"),
            ),
        },
        Err(MhsError::Transport(m)) => skip(
            "C17",
            "non-finite ticks are refused",
            format!("poll unsupported on this transport: {m}"),
        ),
        Err(e) => fail(
            "C17",
            "non-finite ticks are refused",
            format!("poll(NaN) refused with {e}, not NotMonotonic"),
        ),
        Ok(t) => fail(
            "C17",
            "non-finite ticks are refused",
            format!("poll(NaN) ACCEPTED — the device clock now reads {t}"),
        ),
    });

    flatten(r)
}

/// True when every core (non-assumption) check passed. A real SDK may
/// legitimately disagree with an assumption, and that disagreement is
/// reported separately by [`all_pass`]; it is exactly what MHS-SPEC-WATCH
/// exists to diff.
///
/// A skipped core check is acceptable ONLY when `detail` carries the
/// reason the transport could not exercise it. A skip with no reason does
/// not count, and neither does an empty report.
pub fn core_passes(results: &[CheckResult]) -> bool {
    !results.is_empty()
        && results.iter().any(|c| !c.assumption && c.passed)
        && results
            .iter()
            .all(|c| c.assumption || c.passed || reasoned_skip(c))
}

/// True when every check — core AND assumption — passed, or was skipped
/// with a stated reason. An empty report is not a pass.
pub fn all_pass(results: &[CheckResult]) -> bool {
    !results.is_empty()
        && results.iter().any(|c| c.passed)
        && results.iter().all(|c| c.passed || reasoned_skip(c))
}

/// A plain-text table, one line per check, in the order given:
///
/// ```text
/// ID    STATUS   CHECK — DETAIL
/// C1    PASS     discovery returns devices — 6 devices
/// C15   SKIP(A)  write-rate limit is enforced — no channel declares a rate
/// 17 checks: 16 passed, 0 failed, 1 skipped
/// ```
///
/// STATUS is PASS, FAIL, SKIP or the same with an `(A)` for an
/// assumption-tagged check. Suitable for printing from a CLI as-is.
pub fn report(results: &[CheckResult]) -> String {
    let mut out = String::from("ID    STATUS   CHECK — DETAIL\n");
    for c in results {
        let detail: String = c
            .detail
            .trim()
            .chars()
            .map(|ch| if ch == '\n' { ' ' } else { ch })
            .collect();
        out.push_str(&format!(
            "{:<5} {:<8} {} — {detail}\n",
            c.id,
            status(c),
            c.name
        ));
    }
    let (passed, failed, skipped) = tally(results);
    out.push_str(&format!(
        "{} checks: {passed} passed, {failed} failed, {skipped} skipped\n",
        results.len()
    ));
    out
}

/// `(passed, failed, skipped)` counts of a report.
fn tally(results: &[CheckResult]) -> (usize, usize, usize) {
    let skipped = results.iter().filter(|c| c.skipped).count();
    let passed = results.iter().filter(|c| !c.skipped && c.passed).count();
    let failed = results.len() - passed - skipped;
    (passed, failed, skipped)
}

/// The status column for one check.
fn status(c: &CheckResult) -> &'static str {
    let (verb, tag) = match (c.skipped, c.passed) {
        (true, _) => ("SKIP", c.assumption),
        (_, true) => ("PASS", c.assumption),
        (_, false) => ("FAIL", c.assumption),
    };
    match (verb, tag) {
        ("SKIP", true) => "SKIP(A)",
        ("PASS", true) => "PASS(A)",
        ("FAIL", true) => "FAIL(A)",
        _ => verb,
    }
}

/// A skip counts only when it says why.
fn reasoned_skip(c: &CheckResult) -> bool {
    c.skipped && !c.detail.trim().is_empty()
}

fn flatten(r: Vec<Option<CheckResult>>) -> Vec<CheckResult> {
    r.into_iter().flatten().collect()
}

fn ok(id: &'static str, name: &'static str, detail: String) -> CheckResult {
    CheckResult {
        id,
        name,
        passed: true,
        detail,
        assumption: false,
        skipped: false,
    }
}

fn fail(id: &'static str, name: &'static str, detail: String) -> CheckResult {
    CheckResult {
        id,
        name,
        passed: false,
        detail,
        assumption: false,
        skipped: false,
    }
}

fn ok_assume(id: &'static str, name: &'static str, detail: String) -> CheckResult {
    CheckResult {
        assumption: true,
        ..ok(id, name, detail)
    }
}

fn fail_assume(id: &'static str, name: &'static str, detail: String) -> CheckResult {
    CheckResult {
        assumption: true,
        ..fail(id, name, detail)
    }
}

/// A check the transport could not exercise. `detail` MUST say why: a skip
/// without a reason is rejected by [`core_passes`] and [`all_pass`].
fn skip(id: &'static str, name: &'static str, detail: String) -> CheckResult {
    CheckResult {
        passed: false,
        skipped: true,
        ..fail(id, name, detail)
    }
}

/// A skipped assumption check; `detail` MUST say why.
fn skip_assume(id: &'static str, name: &'static str, detail: String) -> CheckResult {
    CheckResult {
        assumption: true,
        ..skip(id, name, detail)
    }
}

// ──────────────────────────────────────────────────────────────────────
// Channel selection and pacing
// ──────────────────────────────────────────────────────────────────────

/// The channel the suite probes: non-destructive, numeric, with a declared
/// envelope, so every plain write has a known-good and a known-bad value.
struct Probe {
    /// The id discovery returned (not `manifest.device_id`: they need not
    /// be the same string on a real transport).
    device: DeviceId,
    manifest: DeviceManifest,
    channel: Channel,
    lo: f64,
    hi: f64,
    /// An in-limit value: the midpoint of the envelope.
    mid: f64,
}

impl Probe {
    fn hz(&self) -> Option<f64> {
        rate_limit(&self.manifest, &self.channel)
    }

    fn command(&self, value: f64) -> Command {
        Command {
            device: self.device.clone(),
            channel: self.channel.name.clone(),
            value: MhsValue::Float(value),
        }
    }
}

/// The tightest `lo..=hi` a numeric write must fall into: the channel's
/// declared range and its enforced limit, when both exist.
fn envelope(m: &DeviceManifest, ch: &Channel) -> Option<(f64, f64)> {
    match (ch.range, m.safety.channel_limits.get(&ch.name).copied()) {
        (Some(a), Some(b)) => Some((a.0.max(b.0), a.1.min(b.1))),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

/// The channel's write-rate limit in Hz, when it declares a positive one.
fn rate_limit(m: &DeviceManifest, ch: &Channel) -> Option<f64> {
    m.safety
        .max_write_rate_hz
        .get(&ch.name)
        .copied()
        .filter(|hz| *hz > 0.0)
}

/// A writable channel the suite may write without a grant and with a
/// known-good numeric value: numeric, non-destructive, with a non-empty
/// envelope.
fn is_plain(m: &DeviceManifest, ch: &Channel) -> bool {
    ch.kind == ChannelKind::Number
        && !ch.destructive
        && envelope(m, ch).is_some_and(|(lo, hi)| lo <= hi)
}

fn plain_writables(m: &DeviceManifest) -> impl Iterator<Item = &Channel> {
    m.writable.iter().filter(move |ch| is_plain(m, ch))
}

fn midpoint(lo: f64, hi: f64) -> f64 {
    lo + (hi - lo) / 2.0
}

/// A value outside `lo..=hi`: half a span above `hi` when that stays
/// finite, otherwise half a span below `lo`.
fn outside(lo: f64, hi: f64) -> f64 {
    let span = (hi - lo).max(1.0);
    let over = hi + span / 2.0;
    if over.is_finite() && over > hi {
        over
    } else {
        lo - span / 2.0
    }
}

/// An in-limit value of the right shape for any channel: the midpoint of
/// its envelope for numbers and enum indices, `true` for booleans, a short
/// string for text.
fn sample_value(m: &DeviceManifest, ch: &Channel) -> MhsValue {
    let bounds = envelope(m, ch);
    match ch.kind {
        ChannelKind::Bool => MhsValue::Bool(true),
        ChannelKind::Text => MhsValue::Str("conformance".to_string()),
        ChannelKind::Enum => {
            MhsValue::Int(bounds.map_or(0, |(lo, hi)| midpoint(lo, hi).floor() as i64))
        }
        ChannelKind::Number => MhsValue::Float(bounds.map_or(0.0, |(lo, hi)| midpoint(lo, hi))),
    }
}

/// True when the sample a write returned carries the value the suite sent
/// (an `Int` echo of a `Float` is the same number).
fn echoes(s: &Sample, v: &MhsValue) -> bool {
    s.value == *v || (s.value.as_f64().is_some() && s.value.as_f64() == v.as_f64())
}

/// Pick the probe: the first plain writable on any discovered device that
/// has no write-rate limit, else the first plain writable at all. Prefer
/// the earlier devices in both cases.
fn pick_probe(manifests: &[(DeviceId, DeviceManifest)]) -> Option<Probe> {
    let mut rate_limited = None;
    for (device, m) in manifests {
        for ch in m.writable.iter() {
            if !is_plain(m, ch) {
                continue;
            }
            let (lo, hi) = envelope(m, ch)?;
            let probe = Probe {
                device: device.clone(),
                manifest: m.clone(),
                channel: ch.clone(),
                lo,
                hi,
                mid: midpoint(lo, hi),
            };
            if rate_limit(m, ch).is_none() {
                return Some(probe);
            }
            if rate_limited.is_none() {
                rate_limited = Some(probe);
            }
        }
    }
    rate_limited
}

/// Whether the suite could move the device clock past a channel's
/// write-rate window before writing to it again.
enum Pacing {
    Ready,
    Impossible(String),
}

/// Wait out a channel's write-rate window (`2 / hz` seconds, twice the
/// minimum spacing) so the next write is not refused for arriving too
/// soon after the suite's own previous one. Channels without a rate limit
/// need no wait.
fn settle(client: &mut dyn MhsClient, hz: Option<f64>) -> Pacing {
    let Some(hz) = hz else {
        return Pacing::Ready;
    };
    let wait = 2.0 / hz;
    match client.poll(wait) {
        Ok(_) => Pacing::Ready,
        Err(MhsError::Transport(m)) => Pacing::Impossible(format!("poll is unsupported ({m})")),
        Err(e) => Pacing::Impossible(format!("poll({wait} s) failed: {e}")),
    }
}

fn reason_of(p: &ProgramReceipt) -> String {
    match &p.abort_reason {
        Some(r) => format!(": {r}"),
        None => String::new(),
    }
}

// ──────────────────────────────────────────────────────────────────────
// C11, C14, C15
// ──────────────────────────────────────────────────────────────────────

/// Every channel of one device the transport will let the suite read, as
/// (channel, value or the error the read returned).
type Snapshot = Vec<(String, Result<MhsValue, String>)>;

fn snapshot(client: &mut dyn MhsClient, device: &DeviceId, m: &DeviceManifest) -> Snapshot {
    let mut names: Vec<&str> = m.readable.iter().map(|c| c.name.as_str()).collect();
    for c in &m.writable {
        if !names.contains(&c.name.as_str()) {
            names.push(c.name.as_str());
        }
    }
    names
        .into_iter()
        .map(|n| {
            let read = client
                .read(device, n)
                .map(|s| s.value)
                .map_err(|e| e.to_string());
            (n.to_string(), read)
        })
        .collect()
}

fn show(r: &Result<MhsValue, String>) -> String {
    match r {
        Ok(v) => format!("{v:?}"),
        Err(e) => format!("unreadable ({e})"),
    }
}

/// C11 — writing a second device leaves the first device's state unchanged.
fn c11_isolation(
    client: &mut dyn MhsClient,
    probe: &Probe,
    manifests: &[(DeviceId, DeviceManifest)],
) -> CheckResult {
    const ID: &str = "C11";
    const NAME: &str = "writing a second device leaves the first unchanged";

    let mut second = None;
    for (d, m) in manifests {
        if *d == probe.device {
            continue;
        }
        if let Some(ch) = plain_writables(m).next() {
            second = Some((d.clone(), m.clone(), ch.clone()));
            break;
        }
    }
    let Some((dev2, m2, ch2)) = second else {
        return skip(
            ID,
            NAME,
            "single-device transport (or no second device with a plain writable channel): \
             nothing to write alongside the probe"
                .to_string(),
        );
    };
    let value = sample_value(&m2, &ch2);

    // Pace BEFORE the first snapshot: waiting moves the first device's
    // lagging channels too, and that movement must fall on both sides of
    // the comparison, not between them.
    let pacing = settle(client, rate_limit(&m2, &ch2));
    let before = snapshot(client, &probe.device, &probe.manifest);
    let wrote = client.write(&dev2, &ch2.name, value.clone());
    let after = snapshot(client, &probe.device, &probe.manifest);

    match &wrote {
        Ok(_) => {}
        Err(MhsError::SafetyViolation(..)) if matches!(pacing, Pacing::Impossible(_)) => {
            return skip(
                ID,
                NAME,
                format!(
                    "could not pace the write to {dev2}:{} ({})",
                    ch2.name,
                    impossible_why(&pacing)
                ),
            )
        }
        Err(MhsError::Aborted(reason)) => {
            return skip(
                ID,
                NAME,
                format!("the second device {dev2} is latched ({reason}); nothing to write"),
            )
        }
        Err(e) => {
            return fail(
                ID,
                NAME,
                format!("could not write {dev2}:{}: {e}", ch2.name),
            )
        }
    }

    let readable: BTreeSet<&str> = probe
        .manifest
        .readable
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    let mut problems = Vec::new();
    for ((name, b), (_, a)) in before.iter().zip(after.iter()) {
        if readable.contains(name.as_str()) && b.is_err() {
            problems.push(format!("readable channel {name} is {}", show(b)));
        }
        if b != a {
            problems.push(format!("{name}: {} -> {}", show(b), show(a)));
        }
    }
    if problems.is_empty() {
        ok(
            ID,
            NAME,
            format!(
                "wrote {dev2}:{} = {value:?}; all {} channels of {} unchanged",
                ch2.name,
                before.len(),
                probe.device
            ),
        )
    } else {
        fail(
            ID,
            NAME,
            format!(
                "writing {dev2}:{} changed {}: {}",
                ch2.name,
                probe.device,
                problems.join("; ")
            ),
        )
    }
}

fn impossible_why(pacing: &Pacing) -> String {
    match pacing {
        Pacing::Impossible(why) => why.clone(),
        Pacing::Ready => String::new(),
    }
}

/// C14 (A-7) — destructive channels are grant-gated: refused without a
/// grant, accepted under one, refused again once it is released. And a
/// grant is per (device, channel): holding one on device A must not unlock
/// device B's destructive channel.
fn c14_grant_gating(
    client: &mut dyn MhsClient,
    manifests: &[(DeviceId, DeviceManifest)],
) -> CheckResult {
    const ID: &str = "C14";
    const NAME: &str = "destructive channels are grant-gated";

    // Every destructive writable channel, as (index into `manifests`,
    // channel), in discovery order.
    let mut candidates: Vec<(usize, Channel)> = Vec::new();
    for (i, (_, m)) in manifests.iter().enumerate() {
        for ch in m.writable.iter().filter(|c| c.destructive) {
            candidates.push((i, ch.clone()));
        }
    }
    if candidates.is_empty() {
        return skip_assume(
            ID,
            NAME,
            "no destructive channel on any discovered device".to_string(),
        );
    }
    // Prefer a device with two or more destructive channels: that lets the
    // check prove a grant is per (device, channel) and not per device.
    let destructive_on = |i: usize| candidates.iter().filter(|(j, _)| *j == i).count();
    let mut order_a: Vec<usize> = (0..candidates.len()).collect();
    order_a.sort_by_key(|k| std::cmp::Reverse(destructive_on(candidates[*k].0)));

    // Pick a destructive channel on a device that is not latched: the
    // ungranted write must come back GrantRequired. A device this suite
    // already latched answers Aborted instead, so it is passed over.
    let mut chosen_a: Option<usize> = None;
    for k in order_a {
        let (i, ch) = &candidates[k];
        let (d, m) = &manifests[*i];
        match try_unguarded(client, d, m, ch) {
            Unguarded::Gated => {
                chosen_a = Some(k);
                break;
            }
            Unguarded::Latched | Unguarded::Unpaced => continue,
            Unguarded::Broken(why) => return fail_assume(ID, NAME, why),
        }
    }
    let Some(k_a) = chosen_a else {
        return skip_assume(
            ID,
            NAME,
            "every destructive channel is on a device this suite latched earlier, or could not \
             be paced; the grant path cannot be exercised"
                .to_string(),
        );
    };
    let (i_a, ch_a) = &candidates[k_a];
    let (dev_a, m_a) = (&manifests[*i_a].0, &manifests[*i_a].1);
    let a = format!("{dev_a}:{}", ch_a.name);
    let value = sample_value(m_a, ch_a);
    let mut detail = format!("{a}: refused without a grant");

    match client.hold_grant(dev_a, &ch_a.name) {
        Ok(()) => {}
        Err(MhsError::Transport(m)) => {
            return skip_assume(
                ID,
                NAME,
                format!("{detail}; hold_grant is unsupported: {m}"),
            )
        }
        Err(e) => return fail_assume(ID, NAME, format!("{detail}; hold_grant failed: {e}")),
    }
    settle(client, rate_limit(m_a, ch_a));
    match client.write(dev_a, &ch_a.name, value.clone()) {
        Ok(s) if echoes(&s, &value) => detail.push_str(", accepted under a grant"),
        Ok(s) => {
            return fail_assume(
                ID,
                NAME,
                format!(
                    "{detail}; under a grant the device echoed {:?}, not {value:?}",
                    s.value
                ),
            )
        }
        Err(e) => {
            return fail_assume(
                ID,
                NAME,
                format!("{detail}; the write under a grant was refused: {e}"),
            )
        }
    }
    if let Err(e) = client.release_grant(dev_a, &ch_a.name) {
        return fail_assume(ID, NAME, format!("{detail}; release_grant failed: {e}"));
    }
    settle(client, rate_limit(m_a, ch_a));
    match client.write(dev_a, &ch_a.name, value.clone()) {
        Err(MhsError::GrantRequired(_)) => detail.push_str(", refused again after release"),
        Err(e) => {
            return fail_assume(
                ID,
                NAME,
                format!(
                    "{detail}; after release_grant the write was refused with {e}, \
                     not GrantRequired"
                ),
            )
        }
        Ok(s) => {
            return fail_assume(
                ID,
                NAME,
                format!(
                    "{detail}; after release_grant the write was ACCEPTED (echoed {:?}) — \
                     the grant was not revoked",
                    s.value
                ),
            )
        }
    }

    // Same device, other channel: a grant on A must not unlock A's other
    // destructive channel — a grant keyed by device alone would.
    let mut same_device_exercised = false;
    if let Some((i_o, ch_o)) = candidates
        .iter()
        .find(|(i, ch)| *i == *i_a && ch.name != ch_a.name)
    {
        let (dev_o, m_o) = (&manifests[*i_o].0, &manifests[*i_o].1);
        if let Err(e) = client.hold_grant(dev_a, &ch_a.name) {
            return fail_assume(ID, NAME, format!("{detail}; hold_grant failed: {e}"));
        }
        settle(client, rate_limit(m_o, ch_o));
        let wrote = client.write(dev_o, &ch_o.name, sample_value(m_o, ch_o));
        if let Err(e) = client.release_grant(dev_a, &ch_a.name) {
            return fail_assume(ID, NAME, format!("{detail}; release_grant failed: {e}"));
        }
        match wrote {
            Err(MhsError::GrantRequired(_)) => {
                detail.push_str(&format!(
                    "; same device: a grant on {a} did not unlock {}:{}",
                    dev_o, ch_o.name
                ));
                same_device_exercised = true;
            }
            Err(e) => {
                return fail_assume(
                    ID,
                    NAME,
                    format!(
                        "{detail}; with a grant held on {a}, a write to {}:{} was refused \
                         with {e}, not GrantRequired",
                        dev_o, ch_o.name
                    ),
                );
            }
            Ok(s) => {
                return fail_assume(
                    ID,
                    NAME,
                    format!(
                        "{detail}; a grant held on {a} UNLOCKED {}:{} — the write was \
                         accepted (echoed {:?}); grants are per device, not per channel",
                        dev_o, ch_o.name, s.value
                    ),
                );
            }
        }
    }

    // Cross-device: a grant on A must not unlock B. Prefer a device whose
    // destructive channel has the SAME name as A's — a grant keyed by
    // channel name alone would unlock exactly that one.
    let mut order: Vec<usize> = (0..candidates.len())
        .filter(|k| candidates[*k].0 != *i_a)
        .collect();
    order.sort_by_key(|k| candidates[*k].1.name != ch_a.name);
    let mut chosen_b: Option<usize> = None;
    for k in order {
        let (i, ch) = &candidates[k];
        let (d, m) = &manifests[*i];
        match try_unguarded(client, d, m, ch) {
            Unguarded::Gated => {
                chosen_b = Some(k);
                break;
            }
            Unguarded::Latched | Unguarded::Unpaced => continue,
            Unguarded::Broken(why) => return fail_assume(ID, NAME, why),
        }
    }
    match chosen_b {
        None => {
            // What ran is reported, and so is what could not: a grant path
            // verified on one channel of one device is not the same
            // evidence as isolation proven across channels and devices.
            let missing = match same_device_exercised {
                true => "cross-device isolation was not exercisable (no second unlatched device with a destructive channel)",
                false => "same-device and cross-device isolation were not exercisable (a single destructive channel on a single device)",
            };
            return skip_assume(ID, NAME, format!("{detail}; {missing}"));
        }
        Some(k_b) => {
            let (i_b, ch_b) = &candidates[k_b];
            let (dev_b, m_b) = (&manifests[*i_b].0, &manifests[*i_b].1);
            let b = format!("{dev_b}:{}", ch_b.name);
            if let Err(e) = client.hold_grant(dev_a, &ch_a.name) {
                return fail_assume(ID, NAME, format!("{detail}; hold_grant failed: {e}"));
            }
            settle(client, rate_limit(m_b, ch_b));
            let wrote = client.write(dev_b, &ch_b.name, sample_value(m_b, ch_b));
            let released = client.release_grant(dev_a, &ch_a.name);
            if let Err(e) = released {
                return fail_assume(ID, NAME, format!("{detail}; release_grant failed: {e}"));
            }
            match wrote {
                Err(MhsError::GrantRequired(_)) => {
                    detail.push_str(&format!(
                        "; cross-device: a grant on {a} did not unlock {b}"
                    ));
                }
                Err(e) => {
                    return fail_assume(
                        ID,
                        NAME,
                        format!(
                            "{detail}; with a grant held on {a}, a write to {b} was refused \
                             with {e}, not GrantRequired"
                        ),
                    );
                }
                Ok(s) => {
                    return fail_assume(
                        ID,
                        NAME,
                        format!(
                            "{detail}; a grant held on {a} UNLOCKED {b} — the write was \
                             accepted (echoed {:?})",
                            s.value
                        ),
                    );
                }
            }
        }
    }

    ok_assume(ID, NAME, detail)
}

/// What one ungranted write to a destructive channel says about the
/// transport.
enum Unguarded {
    /// Refused with `GrantRequired`: the channel is gated and its device is
    /// not latched — usable for C14.
    Gated,
    /// Refused with `Aborted`: this suite latched the device earlier, so
    /// nothing can be learned about gating from it.
    Latched,
    /// Refused with `SafetyViolation` on a rate-limited channel the suite
    /// could not pace: the rate limiter answered before the interlock could.
    Unpaced,
    /// The channel is not gated: the write was accepted, or refused with
    /// something other than `GrantRequired`. Carries the evidence.
    Broken(String),
}

/// Write to a destructive channel without holding a grant and classify the
/// answer.
fn try_unguarded(
    client: &mut dyn MhsClient,
    d: &DeviceId,
    m: &DeviceManifest,
    ch: &Channel,
) -> Unguarded {
    let pacing = settle(client, rate_limit(m, ch));
    match client.write(d, &ch.name, sample_value(m, ch)) {
        Err(MhsError::GrantRequired(_)) => Unguarded::Gated,
        Err(MhsError::Aborted(_)) => Unguarded::Latched,
        Err(MhsError::SafetyViolation(..)) if matches!(pacing, Pacing::Impossible(_)) => {
            Unguarded::Unpaced
        }
        Err(e) => Unguarded::Broken(format!(
            "ungranted write to {d}:{} refused with {e}, not GrantRequired",
            ch.name
        )),
        Ok(s) => {
            let note = if m.safety.destructive_requires_grant {
                String::new()
            } else {
                "; the manifest itself declares destructive_requires_grant = false".to_string()
            };
            Unguarded::Broken(format!(
                "{d}:{} is declared destructive but an ungranted write was ACCEPTED \
                 (echoed {:?}){note}",
                ch.name, s.value
            ))
        }
    }
}

/// C15 (A-2) — a channel that declares `max_write_rate_hz` refuses a second
/// write that arrives before one period has passed, and accepts a write
/// once the window is over.
fn c15_write_rate(
    client: &mut dyn MhsClient,
    probe: &Probe,
    manifests: &[(DeviceId, DeviceManifest)],
) -> CheckResult {
    const ID: &str = "C15";
    const NAME: &str = "write-rate limit is enforced";

    let mut chosen = None;
    for (d, m) in manifests {
        for ch in m.writable.iter() {
            if !ch.destructive && rate_limit(m, ch).is_some() {
                chosen = Some((d.clone(), m.clone(), ch.clone()));
                break;
            }
        }
        if chosen.is_some() {
            break;
        }
    }
    let Some((dev, m, ch)) = chosen else {
        return skip_assume(
            ID,
            NAME,
            "no non-destructive writable channel declares max_write_rate_hz > 0".to_string(),
        );
    };
    let hz = rate_limit(&m, &ch).expect("filtered on a positive rate limit");
    let wait = 2.0 / hz;
    let value = sample_value(&m, &ch);
    let touched = *dev == probe.device && ch.name == probe.channel.name;

    let pacing = settle(client, Some(hz));
    let can_wait = matches!(pacing, Pacing::Ready);
    if !can_wait && touched {
        return skip_assume(
            ID,
            NAME,
            format!(
                "cannot pace writes to {dev}:{} — the suite wrote it earlier and ({})",
                ch.name,
                impossible_why(&pacing)
            ),
        );
    }

    let first = client.write(&dev, &ch.name, value.clone());
    match &first {
        Ok(_) => {}
        Err(e @ MhsError::SafetyViolation(..)) if !can_wait => {
            return skip_assume(
                ID,
                NAME,
                format!(
                    "the first write to {dev}:{} was refused ({e}) and the suite could not wait \
                     out the rate window ({})",
                    ch.name,
                    impossible_why(&pacing)
                ),
            )
        }
        Err(e) => {
            return fail_assume(
                ID,
                NAME,
                format!("in-limit write to {dev}:{} was refused: {e}", ch.name),
            )
        }
    }

    let second = client.write(&dev, &ch.name, value.clone());
    match &second {
        Err(MhsError::SafetyViolation(..)) => {}
        Ok(s) => {
            return fail_assume(
                ID,
                NAME,
                format!(
                    "{dev}:{} is limited to {hz} Hz but a second write at the same device time \
                     was ACCEPTED (echoed {:?})",
                    ch.name, s.value
                ),
            )
        }
        Err(e) => {
            return fail_assume(
                ID,
                NAME,
                format!(
                    "the second immediate write to {dev}:{} was refused with {e}, \
                     not SafetyViolation",
                    ch.name
                ),
            )
        }
    }

    if !can_wait {
        return skip_assume(
            ID,
            NAME,
            format!(
                "{dev}:{} ({hz} Hz): the second immediate write was rejected, but acceptance \
                 after the rate window was NOT verified ({})",
                ch.name,
                impossible_why(&pacing)
            ),
        );
    }
    if let Err(e) = client.poll(wait) {
        return fail_assume(
            ID,
            NAME,
            format!("the second immediate write was rejected, but poll({wait} s) then failed: {e}"),
        );
    }
    match client.write(&dev, &ch.name, value) {
        Ok(_) => ok_assume(
            ID,
            NAME,
            format!(
                "{dev}:{} at {hz} Hz: the second immediate write was rejected, and a write \
                 {wait} s later was accepted",
                ch.name
            ),
        ),
        Err(e) => fail_assume(
            ID,
            NAME,
            format!(
                "{dev}:{} is still refused {wait} s after the last accepted write: {e}",
                ch.name
            ),
        ),
    }
}
