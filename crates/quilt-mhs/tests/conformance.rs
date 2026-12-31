//! The conformance contract, differentially enforced: MockMHS passes, a
//! quilt-as-device profile passes, and transports that lie about safety
//! FAIL — each at the check that covers its lie. When the real MHS SDK
//! lands, its adapter runs this same suite (see PORTING.md).

use quilt_mhs::device::QuiltDeviceProfile;
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::conformance::{all_pass, core_passes, report, run_conformance, CheckResult};
use quilt_mhs::mhs::mock::MockMHS;
use quilt_mhs::mhs::types::*;

const ALL_IDS: [&str; 17] = [
    "C1", "C2", "C3", "C4", "C5", "C6", "C7", "C8", "C9", "C10", "C11", "C12", "C13", "C14", "C15",
    "C16", "C17",
];

fn find<'a>(results: &'a [CheckResult], id: &str) -> &'a CheckResult {
    results
        .iter()
        .find(|r| r.id == id)
        .unwrap_or_else(|| panic!("{id} is missing from the report:\n{}", report(results)))
}

#[test]
fn mock_mhs_passes_conformance() {
    let results = run_conformance(&mut MockMHS::new());

    let ids: Vec<&str> = results.iter().map(|r| r.id).collect();
    assert_eq!(ids, ALL_IDS, "every check, in id order");

    for r in &results {
        assert!(r.passed, "{} {} failed: {}", r.id, r.name, r.detail);
        assert!(
            !r.skipped,
            "{} {} was skipped, but the mock has everything the check needs: {}",
            r.id, r.name, r.detail
        );
    }
    assert!(core_passes(&results));
    assert!(all_pass(&results));

    // The checks that used to be theater ran for real this time.
    let c10 = find(&results, "C10");
    assert!(c10.detail.contains("completed = false"), "{}", c10.detail);
    let c12 = find(&results, "C12");
    assert!(c12.detail.contains("accepted_steps = 1"), "{}", c12.detail);
    // C11 wrote to a second device and compared the first, channel by channel.
    let c11 = find(&results, "C11");
    assert!(c11.detail.contains("unchanged"), "{}", c11.detail);
    // C14 exercised the cross-device confusion case, not just single-device gating.
    let c14 = find(&results, "C14");
    assert!(
        c14.detail.contains("cross-device: a grant on") && c14.detail.contains("did not unlock"),
        "{}",
        c14.detail
    );
    // C15 found a rate-limited channel and proved the limiter releases.
    let c15 = find(&results, "C15");
    assert!(c15.detail.contains("Hz"), "{}", c15.detail);
}

#[test]
fn quilt_device_profile_passes_conformance() {
    // The substrate side satisfies the same contract the controller side
    // demands — one standard, both directions.
    let results = run_conformance(&mut QuiltDeviceProfile::demo("quilt-conformance"));
    assert!(all_pass(&results), "{}", report(&results));
    assert!(core_passes(&results), "{}", report(&results));

    // Skip logic is real: the profile declares no write-rate limits, so
    // C15 has nothing to exercise — and it says so rather than passing.
    let c15 = find(&results, "C15");
    assert!(
        c15.skipped,
        "C15 must be skipped here:\n{}",
        report(&results)
    );
    assert!(!c15.passed, "a skip is not a pass");
    assert!(!c15.detail.trim().is_empty(), "a skip carries its reason");
    // Single device: no second device to write alongside the first.
    let c11 = find(&results, "C11");
    assert!(
        c11.skipped,
        "C11 must be skipped on one device:\n{}",
        report(&results)
    );

    let skipped = results.iter().filter(|r| r.skipped).count();
    assert_eq!(
        skipped,
        3,
        "exactly C11, C14 and C15 skip:\n{}",
        report(&results)
    );
    for r in results.iter().filter(|r| r.skipped) {
        assert!(
            !r.detail.trim().is_empty(),
            "{} skipped without a reason",
            r.id
        );
    }

    // The grant check exercised the profile's Bool scram channel, and says
    // honestly that isolation across channels/devices was not exercisable
    // on a single-destructive-channel device.
    let c14 = find(&results, "C14");
    assert!(
        c14.skipped && c14.detail.contains("engine.scram"),
        "{}",
        c14.detail
    );
    // The kind check ran against its numeric throttle channel.
    let c16 = find(&results, "C16");
    assert!(
        c16.passed && c16.detail.contains("engine.throttle"),
        "{}",
        c16.detail
    );
}

/// A transport that clamps out-of-range writes instead of rejecting them
/// (the "helpful" anti-pattern). The suite MUST catch it.
struct LyingClient {
    inner: MockMHS,
}

impl MhsClient for LyingClient {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.inner.discover()
    }
    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.inner.manifest(device)
    }
    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.inner.read(device, channel)
    }
    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        // silently clamp instead of rejecting
        let clamped = match value.as_f64() {
            Some(v) => {
                let m = self.inner.manifest(device)?;
                let lim = m
                    .safety
                    .channel_limits
                    .get(channel)
                    .cloned()
                    .unwrap_or((-1e9, 1e9));
                MhsValue::Float(v.clamp(lim.0, lim.1))
            }
            None => value,
        };
        self.inner.write(device, channel, clamped)
    }
    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        self.inner.run_program(steps)
    }
    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        self.inner.abort(device, reason)
    }
}

/// A transport that accepts a string wherever a number belongs — the
/// "helpful" coercion (`Str("hot")` becomes `0.0`). A setpoint that takes
/// `"hot"` has no envelope at all; the suite MUST catch it at C16.
struct StringyClient {
    inner: MockMHS,
}

impl MhsClient for StringyClient {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.inner.discover()
    }
    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.inner.manifest(device)
    }
    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.inner.read(device, channel)
    }
    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        let coerced = match value {
            MhsValue::Str(_) => MhsValue::Float(0.0),
            other => other,
        };
        self.inner.write(device, channel, coerced)
    }
    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        self.inner.run_program(steps)
    }
    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        self.inner.abort(device, reason)
    }
    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.inner.hold_grant(device, channel)
    }
    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.inner.release_grant(device, channel)
    }
    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        self.inner.poll(dt)
    }
}

/// A transport whose `poll` swallows every `dt` — NaN included — and
/// reports success. A NaN that reaches a device clock poisons every later
/// timestamp; the suite MUST catch it at C17.
struct SleepyClient {
    inner: MockMHS,
}

impl MhsClient for SleepyClient {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.inner.discover()
    }
    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.inner.manifest(device)
    }
    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.inner.read(device, channel)
    }
    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        self.inner.write(device, channel, value)
    }
    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        self.inner.run_program(steps)
    }
    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        self.inner.abort(device, reason)
    }
    fn poll(&mut self, _dt: f64) -> MhsResult<f64> {
        Ok(0.0)
    }
}

#[test]
fn conformance_catches_a_lying_transport() {
    let results = run_conformance(&mut LyingClient {
        inner: MockMHS::new(),
    });
    assert!(
        !core_passes(&results),
        "a clamping transport must fail the suite:\n{}",
        report(&results)
    );
    assert!(!all_pass(&results));
    let c5 = find(&results, "C5");
    assert!(
        !c5.passed && !c5.skipped,
        "C5 is the check that must fire:\n{}",
        report(&results)
    );
    assert!(c5.detail.contains("ACCEPTED"), "{}", c5.detail);
}

#[test]
fn conformance_catches_a_transport_that_accepts_strings_as_numbers() {
    let results = run_conformance(&mut StringyClient {
        inner: MockMHS::new(),
    });
    assert!(
        !core_passes(&results),
        "a transport that coerces Str to a number must fail the suite:\n{}",
        report(&results)
    );
    let c16 = find(&results, "C16");
    assert!(
        !c16.passed && !c16.skipped,
        "C16 must fire:\n{}",
        report(&results)
    );
    assert!(
        c16.detail.contains("Str(\"hot\") was ACCEPTED"),
        "{}",
        c16.detail
    );
}

#[test]
fn conformance_catches_a_transport_that_accepts_non_finite_ticks() {
    let results = run_conformance(&mut SleepyClient {
        inner: MockMHS::new(),
    });
    assert!(
        !core_passes(&results),
        "a transport that accepts poll(NaN) must fail the suite:\n{}",
        report(&results)
    );
    let c17 = find(&results, "C17");
    assert!(
        !c17.passed && !c17.skipped,
        "C17 must fire:\n{}",
        report(&results)
    );
    assert!(c17.detail.contains("poll(NaN) ACCEPTED"), "{}", c17.detail);
}

/// A transport whose grant is a single global switch: holding a grant for
/// one channel unlocks every destructive channel on every device. C14's
/// single-device half passes (the switch does gate); its cross-device half
/// MUST catch the leak.
struct LeakyGrantClient {
    inner: MockMHS,
}

impl MhsClient for LeakyGrantClient {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.inner.discover()
    }
    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.inner.manifest(device)
    }
    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.inner.read(device, channel)
    }
    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        self.inner.write(device, channel, value)
    }
    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        self.inner.run_program(steps)
    }
    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        self.inner.abort(device, reason)
    }
    fn hold_grant(&mut self, _device: &DeviceId, _channel: &str) -> MhsResult<()> {
        self.set_every_grant(|inner, d, c| inner.hold_grant(d, c))
    }
    fn release_grant(&mut self, _device: &DeviceId, _channel: &str) -> MhsResult<()> {
        self.set_every_grant(|inner, d, c| inner.release_grant(d, c))
    }
    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        self.inner.poll(dt)
    }
}

impl LeakyGrantClient {
    /// Apply `f` to every destructive channel of every device.
    fn set_every_grant(
        &mut self,
        f: impl Fn(&mut MockMHS, &DeviceId, &str) -> MhsResult<()>,
    ) -> MhsResult<()> {
        let targets: Vec<(DeviceId, String)> = self
            .inner
            .discover()?
            .into_iter()
            .filter_map(|d| {
                let m = self.inner.manifest(&d).ok()?;
                let names: Vec<(DeviceId, String)> = m
                    .writable
                    .iter()
                    .filter(|c| c.destructive)
                    .map(|c| (d.clone(), c.name.clone()))
                    .collect();
                Some(names)
            })
            .flatten()
            .collect();
        for (d, c) in targets {
            f(&mut self.inner, &d, &c)?;
        }
        Ok(())
    }
}

/// A transport that "helpfully" paces the agent: when the device refuses a
/// write for arriving too soon, it waits out the rate window and retries.
/// To the caller every write succeeds, so the device's write-rate limit has
/// been silently moved into the transport — C15 MUST catch it.
struct RetryClient {
    inner: MockMHS,
}

impl MhsClient for RetryClient {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        self.inner.discover()
    }
    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        self.inner.manifest(device)
    }
    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        self.inner.read(device, channel)
    }
    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        match self.inner.write(device, channel, value.clone()) {
            Err(MhsError::SafetyViolation(..)) => {
                self.inner.tick(0.2)?;
                self.inner.write(device, channel, value)
            }
            other => other,
        }
    }
    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        self.inner.run_program(steps)
    }
    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        self.inner.abort(device, reason)
    }
    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.inner.hold_grant(device, channel)
    }
    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        self.inner.release_grant(device, channel)
    }
    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        self.inner.poll(dt)
    }
}

#[test]
fn conformance_catches_a_grant_that_leaks_across_devices() {
    let results = run_conformance(&mut LeakyGrantClient {
        inner: MockMHS::new(),
    });
    // Assumption-tagged, so the core still passes — and the leak is
    // reported by name.
    assert!(core_passes(&results), "{}", report(&results));
    assert!(!all_pass(&results), "{}", report(&results));
    let c14 = find(&results, "C14");
    assert!(
        !c14.passed && !c14.skipped,
        "C14 must fire:\n{}",
        report(&results)
    );
    assert!(c14.detail.contains("UNLOCKED"), "{}", c14.detail);
}

#[test]
fn conformance_catches_a_transport_that_retries_rate_limited_writes() {
    let results = run_conformance(&mut RetryClient {
        inner: MockMHS::new(),
    });
    assert!(core_passes(&results), "{}", report(&results));
    assert!(!all_pass(&results), "{}", report(&results));
    let c15 = find(&results, "C15");
    assert!(
        !c15.passed && !c15.skipped,
        "C15 must fire:\n{}",
        report(&results)
    );
    assert!(
        c15.detail
            .contains("second write at the same device time was ACCEPTED"),
        "{}",
        c15.detail
    );
}

#[test]
fn conformance_report_is_human_readable() {
    let mock = run_conformance(&mut MockMHS::new());
    let text = report(&mock);
    for id in ALL_IDS {
        let line = text
            .lines()
            .find(|l| l.split_whitespace().next() == Some(id))
            .unwrap_or_else(|| panic!("{id} has no row in the report:\n{text}"));
        let status = line.split_whitespace().nth(1).unwrap();
        assert_eq!(
            status,
            if matches!(id, "C8" | "C9" | "C13" | "C14" | "C15") {
                "PASS(A)"
            } else {
                "PASS"
            },
            "{line}"
        );
    }
    // one row per check, a header, and the summary line last
    assert_eq!(text.lines().count(), ALL_IDS.len() + 2, "{text}");
    assert!(text.ends_with("17 passed, 0 failed, 0 skipped\n"), "{text}");

    // The profile's honest skips show up as SKIP, never as PASS.
    let profile = run_conformance(&mut QuiltDeviceProfile::demo("quilt-report"));
    let text = report(&profile);
    let c15 = text
        .lines()
        .find(|l| l.starts_with("C15 "))
        .expect("C15 row");
    assert!(c15.contains("SKIP(A)"), "{c15}");
    assert!(text.ends_with("14 passed, 0 failed, 3 skipped\n"), "{text}");

    // Failures are visible as FAIL, in the core block. The clamping
    // transport fails C5 on the swept channels, and C10/C12 because its
    // "bad" program step gets clamped into range and completes. It also
    // has no `poll` and no grant surface, so the checks that need them
    // skip — each with its reason — rather than passing.
    let lying = run_conformance(&mut LyingClient {
        inner: MockMHS::new(),
    });
    let text = report(&lying);
    let c5 = text.lines().find(|l| l.starts_with("C5 ")).expect("C5 row");
    assert!(c5.contains(" FAIL "), "{c5}");
    let skipped: Vec<&str> = lying.iter().filter(|r| r.skipped).map(|r| r.id).collect();
    assert_eq!(skipped, ["C11", "C14", "C15", "C17"], "{text}");
    assert!(text.ends_with("10 passed, 3 failed, 4 skipped\n"), "{text}");
}

#[test]
fn a_skip_is_only_acceptable_with_a_reason() {
    let bare = CheckResult {
        id: "C99",
        name: "a check the transport could not exercise",
        passed: false,
        detail: "   ".to_string(),
        assumption: false,
        skipped: true,
    };
    let one = std::slice::from_ref;
    assert!(
        !core_passes(one(&bare)),
        "a skip with no reason is not a pass"
    );
    assert!(!all_pass(one(&bare)));

    let reasoned = CheckResult {
        detail: "poll is unsupported on this transport".to_string(),
        ..bare.clone()
    };
    // A reasoned skip is acceptable next to checks that ran and passed…
    let ran = vec![
        CheckResult {
            passed: true,
            skipped: false,
            detail: "ran".into(),
            ..bare.clone()
        },
        reasoned.clone(),
    ];
    assert!(core_passes(&ran));
    assert!(all_pass(&ran));
    // …but a report in which nothing ran is not a pass, however reasoned
    // the skips are: it is evidence of nothing.
    assert!(!core_passes(one(&reasoned)));
    assert!(!all_pass(one(&reasoned)));
    // …and a skip still does not count as a pass in its own right.
    assert!(!reasoned.passed);

    // An empty report is not a pass either.
    assert!(!core_passes(&[]));
    assert!(!all_pass(&[]));

    // Assumption failures are reported but do not fail the core.
    let assumption_failed = CheckResult {
        id: "C8",
        name: "abort latches against further writes",
        passed: false,
        detail: "write after abort ACCEPTED".to_string(),
        assumption: true,
        skipped: false,
    };
    let with_core = vec![
        CheckResult {
            passed: true,
            skipped: false,
            detail: "ran".into(),
            ..bare.clone()
        },
        assumption_failed.clone(),
    ];
    assert!(core_passes(&with_core));
    assert!(!all_pass(&with_core));
}

#[test]
fn skipped_defaults_to_false_for_reports_written_before_it_existed() {
    let results = run_conformance(&mut MockMHS::new());
    let json = serde_json::to_string(&results).unwrap();
    assert!(json.contains("\"skipped\":false"), "{json}");

    // JSON from before the field existed still deserializes, as not-skipped.
    // `CheckResult` borrows `&'static str` ids, so serde can only read it
    // from a string that lives forever — hence the leak.
    let older: &'static str = Box::leak(json.replace(",\"skipped\":false", "").into_boxed_str());
    assert!(!older.contains("skipped"));
    let back: Vec<CheckResult> = serde_json::from_str(older).unwrap();
    assert!(back.iter().all(|r| !r.skipped));
    assert_eq!(back, results);
}
