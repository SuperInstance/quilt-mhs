//! The audit log: a hash-chained record of every call that crossed a
//! transport, tamper-evident by SHA-256. (Round 3, feature `audit`.)
//!
//! [`AuditLog<C>`] wraps any [`MhsClient`] and records every call — what
//! was asked and what came back — in order, and chains the records with
//! SHA-256 so that [`verify`](AuditLog::verify) detects a changed, removed
//! or reordered record. The wrapper is transparent: every result and every
//! error passes through unchanged, and the conformance suite reports the
//! same through the log as around it.
//!
//! # What is recorded
//!
//! One [`AuditRecord`] per call to the wrapped transport:
//!
//! | member | meaning |
//! |---|---|
//! | `seq` | position in the log, from 1, with no gaps |
//! | `wall_ms` | the host wall clock when the call was recorded, in milliseconds since the Unix epoch |
//! | `op` | what was asked: the method and its arguments ([`AuditOp`]) |
//! | `outcome` | what came back: the result as JSON, or the error's kind and message ([`Outcome`]) |
//! | `prev_hash` | the `hash` of the previous record; 32 zero bytes for the first |
//! | `hash` | SHA-256 over the rest of the record, in canonical form (below) |
//!
//! Every method is recorded, including the ones an agent must never call.
//! `disturb` (fault injection, A-15) is audited like a write, under its own
//! name: a disturbance that the log cannot show is indistinguishable from a
//! device that misbehaved on its own. `preflight` is recorded too — it
//! changes nothing on the device, but it is a question someone asked, and
//! the answer they were given.
//!
//! The hash is over content, not bytes: reformatting a line (whitespace, the
//! order of members) does not break verification, and changing any value
//! does.
//!
//! # What the chain proves, and what it does not
//!
//! `verify()` recomputes every hash and walks the chain. For the records
//! that are present it proves:
//!
//! - **content integrity** — every field of a record is as it was when the
//!   record was written, because each record's hash covers all of them;
//! - **order and completeness in the middle** — record *n* hashes record
//!   *n − 1*, so a record removed from the middle, two records swapped, or
//!   a record inserted between two others breaks the `prev_hash` link or the
//!   `seq` numbering (or both);
//! - **that the log begins at record 1** — a log whose first record is not
//!   `seq` 1 with a zero `prev_hash` has lost its beginning;
//! - **that the wall clock never went backwards** from one record to the
//!   next.
//!
//! It does not prove:
//!
//! - **who issued a command.** Nothing here authenticates anyone. The log
//!   records what crossed the transport, not who was driving it, and a
//!   process that can write to the log file can replace it with a new chain
//!   that is perfectly consistent. A chain proves a log is intact; it does
//!   not prove it is the log.
//! - **that the end of the log is intact.** Removing records from the tail
//!   leaves a shorter chain that verifies. This cannot be detected from the
//!   log alone — see *Pinning the head*.
//! - **the time, against the world's clock.** `wall_ms` is the host's own
//!   clock. The chain shows that clock never stepped backwards between two
//!   records; it does not show the clock was right.
//! - **anything about a call that did not return.** A call that panics inside
//!   the transport leaves no record.
//!
//! # Pinning the head
//!
//! To make a truncated tail visible, an operator pins the head —
//! [`head()`](AuditLog::head), the hash of the last record — somewhere the
//! log cannot reach: a signed note, a ticket, a write-once store, another
//! log. [`verify_against()`](AuditLog::verify_against) then checks a log
//! against the pinned value: a log whose head differs from its pin has lost
//! records from its tail, or gained some. Pin the head when a session ends
//! and whenever the log is rotated or handed over; a head pinned at the end
//! of a session covers the whole session.
//!
//! The head of an empty log is 32 zero bytes — the same as the first
//! record's `prev_hash` — so an empty log cannot be told from a log whose
//! every record was removed, unless its head was pinned while it still had
//! records.
//!
//! # The encoding
//!
//! [`to_jsonl()`](AuditLog::to_jsonl) writes one compact JSON object per
//! line, both hashes as 64 lowercase hex digits.
//! [`from_jsonl()`](AuditLog::from_jsonl) parses the lines and verifies the
//! chain before it returns anything: a log that does not verify is not
//! loaded.
//!
//! A record's `hash` is the SHA-256 of the record's JSON *without* its
//! `hash` member, written in the log's canonical form: compact, and with the
//! members of every object — the record's own, and every object inside it —
//! in sorted key order. One rule for every object, on purpose. The order
//! `serde_json` itself writes members in is not fixed: a struct's fields go
//! in the order their Rust type declares them, a `serde_json::Map`'s in an
//! order that depends on its `preserve_order` feature, and a result arrives
//! with whatever order the transport produced. A record has to hash the
//! same in every build, whatever it holds, so the log imposes one rule
//! instead of inheriting several — and a verifier in another language needs
//! to know nothing about which Rust type produced which member. The line is
//! that same JSON with `,"hash":"…"` appended, so the bytes that were
//! hashed are exactly the line up to that member. A verifier must write
//! numbers as `serde_json` does (shortest round-trip form; `65.0` keeps its
//! fraction).
//!
//! A commanded value is written in the crate's wire form, exactly as
//! [`MhsValue`] serializes: `{"Float": 65.0}`, `{"Int": 65}`, `{"Bool":
//! true}`, `{"Str": "x"}`, `"Null"`. A value inside a *result* is natural
//! JSON, as [`MhsValue::to_json`] writes it (`65.0`). A non-finite number
//! has no JSON form, and a write of NaN that the log cannot represent is
//! exactly the write an auditor has to see, so the log spells such a number
//! by name where it is commanded — `{"Float": "nan"}`, `{"Float": "inf"}`,
//! `{"Float": "-inf"}` for a value, `"nan"`, `"inf"`, `"-inf"` for the `dt`
//! of a `poll` — using the spellings the wire protocol uses for `dt`. In a
//! result, a sample's value and time use the same spellings; anything else
//! in a result is serialized as its type declares, and a non-finite number
//! there (which only a transport that answers with one can produce) is
//! written as `null`.
//!
//! A line that is not exactly one record is refused as
//! [`AuditError::Malformed`]: text that is not JSON, a hash that is not 64
//! lowercase hex digits, a member the record does not define, a value that
//! is not a value. Every member of a line that verifies is covered by the
//! chain.

use crate::mhs::client::MhsClient;
use crate::mhs::types::{
    AbortReceipt, Command, DeviceId, DeviceManifest, MhsResult, MhsValue, PreflightReport,
    ProgramReceipt, Sample,
};
use crate::mhs::wire::WireErrorKind;
use serde::de::Error as DeError;
use serde::ser::{SerializeMap, SerializeStruct, Serializer};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// One audited call: what was asked, what came back, when, and where it sits
/// in the chain.
///
/// Its JSON form is its line in the log ([`AuditLog::to_jsonl`]).
#[derive(Debug, Clone, PartialEq)]
pub struct AuditRecord {
    /// Position in the log, from 1. Contiguous: a gap is a record that is
    /// no longer there.
    pub seq: u64,
    /// The host wall clock when the call was recorded, in milliseconds
    /// since the Unix epoch, as read from `SystemTime::now()` once the call
    /// returned.
    pub wall_ms: u128,
    /// What was asked.
    pub op: AuditOp,
    /// What came back.
    pub outcome: Outcome,
    /// The [`hash`](Self::hash) of the previous record; 32 zero bytes for
    /// the first record of a log.
    pub prev_hash: [u8; 32],
    /// SHA-256 over this record's canonical JSON without `hash` (see the
    /// module docs for the exact bytes).
    pub hash: [u8; 32],
}

/// What was asked of the transport: one variant per method of [`MhsClient`],
/// with the arguments as they were passed.
///
/// Values are written in the crate's wire form, with a non-finite float
/// spelled by name (see the module docs).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum AuditOp {
    /// [`discover`](MhsClient::discover): no arguments.
    Discover,
    /// [`manifest`](MhsClient::manifest) of one device.
    Manifest {
        /// The device whose manifest was asked for.
        device: DeviceId,
    },
    /// [`read`](MhsClient::read) of one channel.
    Read {
        /// The device read.
        device: DeviceId,
        /// The channel read.
        channel: String,
    },
    /// [`write`](MhsClient::write) of one channel.
    Write {
        /// The device written.
        device: DeviceId,
        /// The channel written.
        channel: String,
        /// The value the caller asked for, whether or not the device took
        /// it.
        #[serde(with = "exact_value")]
        value: MhsValue,
    },
    /// [`run_program`](MhsClient::run_program): the steps as passed.
    RunProgram {
        /// The steps of the program, in order.
        #[serde(
            serialize_with = "exact_steps::serialize",
            deserialize_with = "exact_steps::deserialize"
        )]
        steps: Vec<Command>,
    },
    /// [`abort`](MhsClient::abort) of one device.
    Abort {
        /// The device aborted.
        device: DeviceId,
        /// The caller's reason, verbatim.
        reason: String,
    },
    /// [`hold_grant`](MhsClient::hold_grant) for one channel.
    HoldGrant {
        /// The device the grant is on.
        device: DeviceId,
        /// The channel the grant is for.
        channel: String,
    },
    /// [`release_grant`](MhsClient::release_grant) of one channel.
    ReleaseGrant {
        /// The device the grant is on.
        device: DeviceId,
        /// The channel the grant is for.
        channel: String,
    },
    /// [`poll`](MhsClient::poll) by `dt` seconds.
    Poll {
        /// The step asked for, named rather than numbered when it is not a
        /// finite number.
        #[serde(with = "exact_f64")]
        dt: f64,
    },
    /// [`disturb`](MhsClient::disturb): operator-side fault injection (A-15).
    /// Audited under its own name, so the world's doing is never mistaken
    /// for the agent's.
    Disturb {
        /// The device the world acted on.
        device: DeviceId,
        /// The channel the world changed.
        channel: String,
        /// The value physics imposed.
        #[serde(with = "exact_value")]
        value: MhsValue,
    },
    /// [`preflight`](MhsClient::preflight) of one channel: a dry run. It
    /// changes nothing on the device, and is recorded because it was asked.
    Preflight {
        /// The device asked about.
        device: DeviceId,
        /// The channel asked about.
        channel: String,
        /// The value asked about.
        #[serde(with = "exact_value")]
        value: MhsValue,
    },
}

/// What came back from a call.
///
/// A result is the value as JSON. A [`Sample`] is written with a natural
/// `value` ([`MhsValue::to_json`]) and its device time `t`; `discover` an
/// array of device ids; `manifest` the manifest as its type serializes;
/// the receipts as their types serialize; `hold_grant` and `release_grant`
/// `null`; `poll` the clock it returned; `preflight` the report.
///
/// An error is its class and its message. `kind` is the wire protocol's
/// spelling of the class ([`WireErrorKind::as_str`]): `unknown`,
/// `safety_violation`, `grant_required`, `aborted`, `bad_value`,
/// `not_monotonic` or `transport` — the same string the same failure has on
/// the wire, so a log and a capture name it alike. `message` is the error's
/// `Display`, which carries the device, the channel and the limit that
/// fired.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Outcome {
    /// The call returned a value.
    Ok(serde_json::Value),
    /// The call failed.
    Err {
        /// The class of the failure, as the wire spells it.
        kind: String,
        /// The failure's `Display` text.
        message: String,
    },
}

/// Why a log does not verify, or could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditError {
    /// A record's stored `hash` is not the hash of its content, or its
    /// `prev_hash` is not the hash of the record before it. The record's
    /// content was changed after it was recorded, or it is not the record
    /// that followed the one before it.
    HashMismatch {
        /// The `seq` of the first record that does not match.
        seq: u64,
    },
    /// A record is missing: the log has a record numbered `found` where
    /// `expected` should be.
    Gap {
        /// The `seq` the record should have.
        expected: u64,
        /// The `seq` it has.
        found: u64,
    },
    /// The wall clock went backwards from one record to the next. The chain
    /// of records is intact — `verify` checks the whole chain before the
    /// clock — but the timestamps cannot all be right.
    ClockWentBackwards {
        /// The `seq` of the record whose timestamp is earlier than the one
        /// before it.
        seq: u64,
    },
    /// A line is not a record: not JSON, a member the record does not
    /// define, a hash that is not 64 lowercase hex digits, a blank line.
    Malformed(String),
    /// Any other failure to verify. Today: the log's head is not the head
    /// it was pinned to ([`AuditLog::verify_against`]).
    Verify(String),
}

impl fmt::Display for AuditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuditError::HashMismatch { seq } => write!(
                f,
                "record {seq} does not match its hash: its content changed after it was \
                 recorded, or it is not the record that followed the one before it"
            ),
            AuditError::Gap { expected, found } => write!(
                f,
                "record {found} stands where record {expected} should: a record is missing"
            ),
            AuditError::ClockWentBackwards { seq } => write!(
                f,
                "the wall clock went backwards at record {seq}; the chain of records is intact"
            ),
            AuditError::Malformed(what) => write!(f, "the log is not well-formed: {what}"),
            AuditError::Verify(what) => write!(f, "the log does not verify: {what}"),
        }
    }
}

impl std::error::Error for AuditError {}

/// A tamper-evident log in front of a transport: every call reaches `C`
/// and every call is recorded, in order, in a SHA-256 chain.
///
/// Build one with [`new`](Self::new) around any [`MhsClient`], use it in
/// place of the transport, and read the records with
/// [`records()`](Self::records). The log is kept in memory; keep it with
/// [`to_jsonl()`](Self::to_jsonl) and check it with [`verify()`](Self::verify).
/// What the chain proves, what it cannot prove, and how to pin the head so
/// a truncated tail is visible are in the module docs.
///
/// The transport is reached through [`inner()`](Self::inner),
/// [`inner_mut()`](Self::inner_mut) and [`into_inner()`](Self::into_inner).
/// Calls made through `inner_mut()` are not recorded: it exists for the
/// operator-side methods a transport keeps off the trait.
#[derive(Debug, Clone)]
pub struct AuditLog<C: MhsClient> {
    inner: C,
    records: Vec<AuditRecord>,
    next_seq: u64,
}

impl<C: MhsClient> AuditLog<C> {
    /// A log in front of `inner`, with no records. The first record is
    /// `seq` 1.
    pub fn new(inner: C) -> Self {
        AuditLog {
            inner,
            records: Vec::new(),
            next_seq: 1,
        }
    }

    /// Every record, in the order the calls were made.
    pub fn records(&self) -> &[AuditRecord] {
        &self.records
    }

    /// Recompute every hash and walk the chain: each record's `hash` must
    /// be the hash of its content, each record's `prev_hash` the `hash` of
    /// the record before it, the first record's 32 zero bytes, `seq`
    /// contiguous from 1, and `wall_ms` never decreasing.
    ///
    /// The whole chain is checked before the clock, so a
    /// [`ClockWentBackwards`](AuditError::ClockWentBackwards) error means
    /// the records themselves are intact. Only the first failure found is
    /// reported. What this cannot see — a removed tail, a log replaced
    /// wholesale — is in the module docs; pin [`head()`](Self::head) to
    /// close the first.
    pub fn verify(&self) -> Result<(), AuditError> {
        let mut prev_hash = [0u8; 32];
        for (index, record) in self.records.iter().enumerate() {
            let expected = index as u64 + 1;
            if record.seq != expected {
                return Err(AuditError::Gap {
                    expected,
                    found: record.seq,
                });
            }
            if record.prev_hash != prev_hash
                || record_hash(
                    record.seq,
                    record.wall_ms,
                    &record.op,
                    &record.outcome,
                    &record.prev_hash,
                ) != record.hash
            {
                return Err(AuditError::HashMismatch { seq: record.seq });
            }
            prev_hash = record.hash;
        }
        if let Some(rest) = self
            .records
            .windows(2)
            .find(|w| w[1].wall_ms < w[0].wall_ms)
        {
            return Err(AuditError::ClockWentBackwards { seq: rest[1].seq });
        }
        Ok(())
    }

    /// Verify the chain, then check that the log still ends where it was
    /// pinned: the [`head()`](Self::head) must equal `pinned_head`. A log
    /// that verifies but ends elsewhere has lost records from its tail, or
    /// gained some — the one truncation the chain alone cannot see.
    pub fn verify_against(&self, pinned_head: &[u8; 32]) -> Result<(), AuditError> {
        self.verify()?;
        let head = self.head();
        if head != *pinned_head {
            return Err(AuditError::Verify(format!(
                "the log ends at {} but was pinned at {}; records were removed from its tail \
                 or added to it",
                hex(&head),
                hex(pinned_head)
            )));
        }
        Ok(())
    }

    /// The hash of the last record — the value to pin elsewhere so that a
    /// truncated tail is detectable (see the module docs). 32 zero bytes
    /// for an empty log.
    pub fn head(&self) -> [u8; 32] {
        self.records.last().map_or([0u8; 32], |record| record.hash)
    }

    /// The log as text: one compact JSON object per line, each line a
    /// record with its hashes as 64 lowercase hex digits, every line ended
    /// by a newline. An empty log is the empty string.
    pub fn to_jsonl(&self) -> String {
        let mut text = String::new();
        for record in &self.records {
            text.push_str(&serde_json::to_string(record).expect(RECORD_SERIALIZES));
            text.push('\n');
        }
        text
    }

    /// Parse a log written by [`to_jsonl()`](Self::to_jsonl) and verify it.
    /// The transport behind the log is `C::default()`; records added
    /// afterwards continue the chain from the last record loaded.
    ///
    /// Every line must be exactly one record and the chain must verify;
    /// otherwise the log is not returned at all. A final newline is
    /// optional; a blank line anywhere is [`AuditError::Malformed`].
    pub fn from_jsonl(text: &str) -> Result<Self, AuditError>
    where
        C: Default,
    {
        let mut log = AuditLog::new(C::default());
        for (index, line) in lines(text)? {
            let record: AuditRecord = serde_json::from_str(line)
                .map_err(|e| AuditError::Malformed(format!("line {}: {e}", index + 1)))?;
            log.records.push(record);
        }
        log.next_seq = log
            .records
            .last()
            .map_or(1, |record| record.seq.saturating_add(1));
        log.verify()?;
        Ok(log)
    }

    /// The transport behind the log, consuming the log. The records are
    /// dropped with it; write them out first.
    pub fn into_inner(self) -> C {
        self.inner
    }

    /// The transport behind the log.
    pub fn inner(&self) -> &C {
        &self.inner
    }

    /// The transport behind the log, mutably. Calls made through this are
    /// NOT recorded: it is the door to the operator-side methods a
    /// transport keeps off the trait, and to anything else that must not
    /// go through the log.
    pub fn inner_mut(&mut self) -> &mut C {
        &mut self.inner
    }

    /// Record one call: its outcome from its result, then the record at the
    /// end of the chain. The result is returned exactly as it was.
    fn log<T: IntoOutcome>(&mut self, op: AuditOp, result: MhsResult<T>) -> MhsResult<T> {
        let outcome = match &result {
            Ok(value) => Outcome::Ok(value.outcome_json()),
            Err(error) => Outcome::Err {
                kind: WireErrorKind::of(error).as_str().to_owned(),
                message: error.to_string(),
            },
        };
        self.push(op, outcome);
        result
    }

    fn push(&mut self, op: AuditOp, outcome: Outcome) {
        let wall_ms = now_ms();
        let prev_hash = self.head();
        let hash = record_hash(self.next_seq, wall_ms, &op, &outcome, &prev_hash);
        self.records.push(AuditRecord {
            seq: self.next_seq,
            wall_ms,
            op,
            outcome,
            prev_hash,
            hash,
        });
        self.next_seq += 1;
    }
}

impl<C: MhsClient> MhsClient for AuditLog<C> {
    fn discover(&mut self) -> MhsResult<Vec<DeviceId>> {
        let result = self.inner.discover();
        self.log(AuditOp::Discover, result)
    }

    fn manifest(&mut self, device: &DeviceId) -> MhsResult<DeviceManifest> {
        let result = self.inner.manifest(device);
        self.log(
            AuditOp::Manifest {
                device: device.clone(),
            },
            result,
        )
    }

    fn read(&mut self, device: &DeviceId, channel: &str) -> MhsResult<Sample> {
        let result = self.inner.read(device, channel);
        self.log(
            AuditOp::Read {
                device: device.clone(),
                channel: channel.to_owned(),
            },
            result,
        )
    }

    fn write(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        let result = self.inner.write(device, channel, value.clone());
        self.log(
            AuditOp::Write {
                device: device.clone(),
                channel: channel.to_owned(),
                value,
            },
            result,
        )
    }

    fn run_program(&mut self, steps: Vec<Command>) -> MhsResult<ProgramReceipt> {
        let result = self.inner.run_program(steps.clone());
        self.log(AuditOp::RunProgram { steps }, result)
    }

    fn abort(&mut self, device: &DeviceId, reason: &str) -> MhsResult<AbortReceipt> {
        let result = self.inner.abort(device, reason);
        self.log(
            AuditOp::Abort {
                device: device.clone(),
                reason: reason.to_owned(),
            },
            result,
        )
    }

    fn hold_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        let result = self.inner.hold_grant(device, channel);
        self.log(
            AuditOp::HoldGrant {
                device: device.clone(),
                channel: channel.to_owned(),
            },
            result,
        )
    }

    fn release_grant(&mut self, device: &DeviceId, channel: &str) -> MhsResult<()> {
        let result = self.inner.release_grant(device, channel);
        self.log(
            AuditOp::ReleaseGrant {
                device: device.clone(),
                channel: channel.to_owned(),
            },
            result,
        )
    }

    fn poll(&mut self, dt: f64) -> MhsResult<f64> {
        let result = self.inner.poll(dt);
        self.log(AuditOp::Poll { dt }, result)
    }

    fn disturb(&mut self, device: &DeviceId, channel: &str, value: MhsValue) -> MhsResult<Sample> {
        let result = self.inner.disturb(device, channel, value.clone());
        self.log(
            AuditOp::Disturb {
                device: device.clone(),
                channel: channel.to_owned(),
                value,
            },
            result,
        )
    }

    fn preflight(
        &mut self,
        device: &DeviceId,
        channel: &str,
        value: MhsValue,
    ) -> MhsResult<PreflightReport> {
        let result = self.inner.preflight(device, channel, value.clone());
        self.log(
            AuditOp::Preflight {
                device: device.clone(),
                channel: channel.to_owned(),
                value,
            },
            result,
        )
    }
}

// ──────────────────────────────────────────────────────────────────────
// The chain
// ──────────────────────────────────────────────────────────────────────

/// The record without its `hash`, as the JSON both the line and the hash
/// are built from: `seq`, `wall_ms`, `op`, `outcome`, and `prev_hash` as
/// lowercase hex.
///
/// Built as JSON rather than serialized straight from a struct because a
/// record must hash the same in every build: see [`Sorted`].
fn content(
    seq: u64,
    wall_ms: u128,
    op: &AuditOp,
    outcome: &Outcome,
    prev_hash: &[u8; 32],
) -> serde_json::Map<String, serde_json::Value> {
    let mut content = serde_json::Map::new();
    content.insert("seq".into(), seq.into());
    content.insert(
        "wall_ms".into(),
        serde_json::Value::Number(serde_json::Number::from_u128(wall_ms).expect(WALL_MS_FITS)),
    );
    content.insert(
        "op".into(),
        serde_json::to_value(op).expect(RECORD_SERIALIZES),
    );
    content.insert(
        "outcome".into(),
        serde_json::to_value(outcome).expect(RECORD_SERIALIZES),
    );
    content.insert("prev_hash".into(), hex(prev_hash).into());
    content
}

const WALL_MS_FITS: &str = "the wall clock in milliseconds fits a u64 until the year 584 million";

/// `SHA-256(canonical_json({ seq, wall_ms, op, outcome, prev_hash }))`.
fn record_hash(
    seq: u64,
    wall_ms: u128,
    op: &AuditOp,
    outcome: &Outcome,
    prev_hash: &[u8; 32],
) -> [u8; 32] {
    let hashed = content(seq, wall_ms, op, outcome, prev_hash);
    Sha256::digest(canonical_json(&serde_json::Value::Object(hashed))).into()
}

/// A value as the log's canonical JSON: compact, every object's members
/// sorted by key ([`Sorted`]).
fn canonical_json(value: &serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&Sorted(value)).expect(RECORD_SERIALIZES)
}

const RECORD_SERIALIZES: &str =
    "a record is made of strings, numbers and JSON values; writing it cannot fail";

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis())
        // A clock before 1970 is not a clock to trust either, but it is
        // the clock there was; the chain still orders the records.
        .unwrap_or(0)
}

/// The lines of a log: `(0-based index, line)`. A final newline ends the
/// last line and is not a line of its own; any other empty line is not a
/// record and is refused.
fn lines(text: &str) -> Result<Vec<(usize, &str)>, AuditError> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    if let Some(index) = lines.iter().position(|line| line.trim().is_empty()) {
        return Err(AuditError::Malformed(format!(
            "line {} is blank; a line is a record",
            index + 1
        )));
    }
    Ok(lines.into_iter().enumerate().collect())
}

// ──────────────────────────────────────────────────────────────────────
// Hex
// ──────────────────────────────────────────────────────────────────────

const HEX: &[u8; 16] = b"0123456789abcdef";

/// 32 bytes as 64 lowercase hex digits.
fn hex(bytes: &[u8; 32]) -> String {
    let mut text = String::with_capacity(64);
    for byte in bytes {
        text.push(HEX[usize::from(byte >> 4)] as char);
        text.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    text
}

/// The 32 bytes 64 lowercase hex digits name, or `None` for anything else.
/// Strict on purpose: the log writes lowercase, and a second spelling of
/// the same hash is a second thing for a reader to check.
fn unhex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (index, pair) in text.as_bytes().chunks_exact(2).enumerate() {
        let high = HEX.iter().position(|digit| *digit == pair[0])?;
        let low = HEX.iter().position(|digit| *digit == pair[1])?;
        bytes[index] = ((high << 4) | low) as u8;
    }
    Some(bytes)
}

// ──────────────────────────────────────────────────────────────────────
// The record on the line
// ──────────────────────────────────────────────────────────────────────

/// A record as it is read. No member it does not define is accepted, so
/// everything in a line that verifies is covered by the chain.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordIn {
    seq: u64,
    wall_ms: u128,
    op: AuditOp,
    outcome: Outcome,
    prev_hash: String,
    hash: String,
}

/// A record as it is written: its content in canonical form, then `hash`
/// last — so the bytes the hash was taken over are exactly the line up to
/// `,"hash":`.
impl Serialize for AuditRecord {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let content = content(
            self.seq,
            self.wall_ms,
            &self.op,
            &self.outcome,
            &self.prev_hash,
        );
        let entries = sorted_entries(&content);
        let mut object = serializer.serialize_map(Some(entries.len() + 1))?;
        for (key, value) in entries {
            object.serialize_entry(key, &Sorted(value))?;
        }
        object.serialize_entry("hash", &hex(&self.hash))?;
        object.end()
    }
}

impl<'de> Deserialize<'de> for AuditRecord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let record = RecordIn::deserialize(deserializer)?;
        let prev_hash = unhex(&record.prev_hash)
            .ok_or_else(|| D::Error::custom("prev_hash is not 64 lowercase hex digits"))?;
        let hash = unhex(&record.hash)
            .ok_or_else(|| D::Error::custom("hash is not 64 lowercase hex digits"))?;
        Ok(AuditRecord {
            seq: record.seq,
            wall_ms: record.wall_ms,
            op: record.op,
            outcome: record.outcome,
            prev_hash,
            hash,
        })
    }
}

/// An object's members in the log's canonical order: by key.
fn sorted_entries(
    map: &serde_json::Map<String, serde_json::Value>,
) -> Vec<(&str, &serde_json::Value)> {
    let mut entries: Vec<(&str, &serde_json::Value)> = map
        .iter()
        .map(|(key, value)| (key.as_str(), value))
        .collect();
    entries.sort_unstable_by_key(|(key, _)| *key);
    entries
}

/// A JSON value in the log's canonical form: compact, with the members of
/// every object — at every depth — in sorted key order.
///
/// The order `serde_json` itself writes an object's members in is not
/// fixed: a struct's fields go in the order the Rust type declares them, a
/// `serde_json::Map`'s in an order that depends on its `preserve_order`
/// feature, and a result arrives as JSON with whatever order the transport
/// produced. A record has to hash the same in every build and for every
/// result, so the log imposes one rule on every object instead of
/// inheriting several. A verifier in another language then needs to know
/// nothing about which Rust type produced which member: sort, compact,
/// hash.
struct Sorted<'a>(&'a serde_json::Value);

impl Serialize for Sorted<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            serde_json::Value::Object(map) => {
                let entries = sorted_entries(map);
                let mut object = serializer.serialize_map(Some(entries.len()))?;
                for (key, value) in entries {
                    object.serialize_entry(key, &Sorted(value))?;
                }
                object.end()
            }
            serde_json::Value::Array(items) => serializer.collect_seq(items.iter().map(Sorted)),
            scalar => scalar.serialize(serializer),
        }
    }
}

// ──────────────────────────────────────────────────────────────────────
// Values, exactly
// ──────────────────────────────────────────────────────────────────────

/// The name of a non-finite float. The wire's spellings for the `dt` of
/// `poll` (`mhs::wire`), so one vocabulary serves the log and the wire.
fn spelling(x: f64) -> &'static str {
    if x.is_nan() {
        "nan"
    } else if x > 0.0 {
        "inf"
    } else {
        "-inf"
    }
}

/// The float a non-finite spelling names.
fn from_spelling(text: &str) -> Option<f64> {
    match text {
        "nan" => Some(f64::NAN),
        "inf" => Some(f64::INFINITY),
        "-inf" => Some(f64::NEG_INFINITY),
        _ => None,
    }
}

/// An `f64` in a result: a number, or its name.
fn number(x: f64) -> serde_json::Value {
    match serde_json::Number::from_f64(x) {
        Some(number) => serde_json::Value::Number(number),
        None => serde_json::Value::String(spelling(x).to_owned()),
    }
}

/// A value in a result: natural JSON ([`MhsValue::to_json`]), except that a
/// non-finite float is written in the form the log commands it in rather
/// than as the `null` it has no JSON number for.
fn value_json(value: &MhsValue) -> serde_json::Value {
    match value {
        MhsValue::Float(x) if !x.is_finite() => {
            serde_json::json!({ "Float": spelling(*x) })
        }
        _ => value.to_json(),
    }
}

/// A commanded value as it is written: [`MhsValue`]'s own form, except
/// that a non-finite float — which `serde_json` would write as a `null` no
/// value deserializes back from — is written as `{"Float": "nan"}` and
/// alike.
struct ValueRef<'a>(&'a MhsValue);

impl Serialize for ValueRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            MhsValue::Float(x) if !x.is_finite() => {
                let mut fields = serializer.serialize_struct("MhsValue", 1)?;
                fields.serialize_field("Float", spelling(*x))?;
                fields.end()
            }
            value => value.serialize(serializer),
        }
    }
}

/// A commanded value as it is read: [`MhsValue`]'s own form, or a named
/// non-finite float.
struct ValueIn(MhsValue);

impl<'de> Deserialize<'de> for ValueIn {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let json = serde_json::Value::deserialize(deserializer)?;
        if let Some(x) = named_float(&json) {
            return Ok(ValueIn(MhsValue::Float(x)));
        }
        MhsValue::deserialize(json)
            .map(ValueIn)
            .map_err(|e| D::Error::custom(format!("not a value: {e}")))
    }
}

/// The float a `{"Float": "<name>"}` names, when `json` is exactly that.
fn named_float(json: &serde_json::Value) -> Option<f64> {
    let serde_json::Value::Object(map) = json else {
        return None;
    };
    if map.len() != 1 {
        return None;
    }
    from_spelling(map.get("Float")?.as_str()?)
}

mod exact_value {
    //! A commanded [`MhsValue`] with a named
    //! non-finite float.

    use super::{ValueIn, ValueRef};
    use crate::mhs::types::MhsValue;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(
        value: &MhsValue,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        ValueRef(value).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<MhsValue, D::Error> {
        Ok(ValueIn::deserialize(deserializer)?.0)
    }
}

/// The `dt` of a `poll`: a number, or its name.
mod exact_f64 {
    use super::{from_spelling, number};
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(x: &f64, serializer: S) -> Result<S::Ok, S::Error> {
        number(*x).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
        let json = serde_json::Value::deserialize(deserializer)?;
        match json {
            serde_json::Value::Number(n) => n
                .as_f64()
                .ok_or_else(|| D::Error::custom("`dt` is out of range")),
            serde_json::Value::String(s) => from_spelling(&s)
                .ok_or_else(|| D::Error::custom(format!("`dt` is not a number: {s:?}"))),
            other => Err(D::Error::custom(format!("`dt` is not a number: {other}"))),
        }
    }
}

/// A step as it is written.
#[derive(Serialize)]
struct CommandRef<'a> {
    device: &'a str,
    channel: &'a str,
    value: ValueRef<'a>,
}

/// A step as it is read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandIn {
    device: DeviceId,
    channel: String,
    value: ValueIn,
}

/// The steps of a program: each value exactly as a commanded value.
mod exact_steps {
    use super::{CommandIn, CommandRef, ValueRef};
    use crate::mhs::types::Command;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        steps: &[Command],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(steps.iter().map(|step| CommandRef {
            device: &step.device,
            channel: &step.channel,
            value: ValueRef(&step.value),
        }))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<Command>, D::Error> {
        let steps = Vec::<CommandIn>::deserialize(deserializer)?;
        Ok(steps
            .into_iter()
            .map(|step| Command {
                device: step.device,
                channel: step.channel,
                value: step.value.0,
            })
            .collect())
    }
}

// ──────────────────────────────────────────────────────────────────────
// Results as JSON
// ──────────────────────────────────────────────────────────────────────

/// A result type's JSON in the log.
trait IntoOutcome {
    /// This result as the log writes it.
    fn outcome_json(&self) -> serde_json::Value;
}

/// A result whose type's own serialization is what the log writes.
macro_rules! outcome_as_serialized {
    ($($ty:ty),* $(,)?) => {
        $(
            impl IntoOutcome for $ty {
                fn outcome_json(&self) -> serde_json::Value {
                    serde_json::to_value(self).expect(RECORD_SERIALIZES)
                }
            }
        )*
    };
}

outcome_as_serialized!(
    Vec<DeviceId>,
    DeviceManifest,
    ProgramReceipt,
    AbortReceipt,
    PreflightReport,
    (),
);

impl IntoOutcome for f64 {
    fn outcome_json(&self) -> serde_json::Value {
        number(*self)
    }
}

impl IntoOutcome for Sample {
    fn outcome_json(&self) -> serde_json::Value {
        serde_json::json!({
            "device": self.device,
            "channel": self.channel,
            "value": value_json(&self.value),
            "t": number(self.t),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_32_bytes() {
        let bytes: [u8; 32] = core::array::from_fn(|i| (i * 37 + 1) as u8);
        let text = hex(&bytes);
        assert_eq!(text.len(), 64);
        assert!(text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(unhex(&text), Some(bytes));
        assert_eq!(unhex("00"), None);
        assert_eq!(unhex(&text.to_uppercase()), None);
        assert_eq!(unhex(&"0".repeat(63)), None);
    }

    #[test]
    fn the_head_of_an_empty_log_is_zero() {
        let log: AuditLog<crate::MockMHS> = AuditLog::new(crate::MockMHS::new());
        assert_eq!(log.head(), [0u8; 32]);
        assert!(log.records().is_empty());
        assert_eq!(log.to_jsonl(), "");
        assert_eq!(log.verify(), Ok(()));
    }

    #[test]
    fn a_named_float_is_exactly_one_member() {
        assert!(named_float(&serde_json::json!({ "Float": "nan" })).is_some_and(f64::is_nan));
        assert_eq!(
            named_float(&serde_json::json!({ "Float": "inf" })),
            Some(f64::INFINITY)
        );
        assert_eq!(
            named_float(&serde_json::json!({ "Float": "-inf" })),
            Some(f64::NEG_INFINITY)
        );
        assert_eq!(named_float(&serde_json::json!({ "Float": 65.0 })), None);
        assert_eq!(
            named_float(&serde_json::json!({ "Float": "nan", "x": 1 })),
            None
        );
        assert_eq!(named_float(&serde_json::json!({ "Str": "nan" })), None);
        // A spelling in another case is another string, not a number.
        assert_eq!(named_float(&serde_json::json!({ "Float": "NaN" })), None);
    }
}
