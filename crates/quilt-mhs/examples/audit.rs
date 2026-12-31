//! The audit log: a hash-chained record of every call that crossed a
//! transport, tamper-evident by SHA-256.
//!
//! Run it: `cargo run -p quilt-mhs --features audit --example audit`
//!
//! The `audit` feature is off by default (it pulls in `sha2`), and an
//! example must build without it too — so without the feature this file
//! only prints how to enable it.
//!
//! `AuditLog` wraps any `MhsClient` and is an `MhsClient` itself, so the
//! adapter drives it without knowing it is being recorded. Each record's
//! hash covers its own content and the previous record's hash, so a
//! changed value, a removed record or two swapped records all break the
//! chain — and `from_jsonl` refuses to load a log that does not verify.

#[cfg(not(feature = "audit"))]
fn main() {
    println!("this example needs the `audit` feature; run it with:");
    println!("  cargo run -p quilt-mhs --features audit --example audit");
}

#[cfg(feature = "audit")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use quilt_mhs::audit::{AuditError, AuditLog};
    use quilt_mhs::mhs::types::MhsValue;
    use quilt_mhs::{MockMHS, QuiltMhsAdapter};

    // The log wraps the transport; the adapter drives the log. Every call
    // the adapter makes reaches the mock and is recorded on the way.
    let mut quilt = QuiltMhsAdapter::new(AuditLog::new(MockMHS::new()));
    let bath = "mock-thermal-01".to_string();
    quilt.bind_to_device("bath", &bath, "bath.setpoint", &[])?;
    quilt.bind_to_device("temp", &bath, "bath.temperature", &[])?;
    quilt.effect("bath", MhsValue::Float(65.0))?;
    quilt.tick(10.0)?;
    let temp = quilt.view("temp")?.as_f64().unwrap_or(f64::NAN);
    println!("bath is {temp:.1} degC");
    // A refused call is recorded too, with the error it got.
    let refused = quilt.effect("bath", MhsValue::Float(150.0)).unwrap_err();
    println!("refused: {refused}");

    // The log is kept in memory; write it out with `to_jsonl` (one compact
    // JSON object per line, hashes as hex) and pin `head()` elsewhere.
    let log = quilt.client_mut();
    let head: String = log
        .head()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    println!(
        "{} records, verify() -> {:?}, head to pin: {}…",
        log.records().len(),
        log.verify(),
        &head[..16]
    );
    let jsonl = log.to_jsonl();
    for (index, line) in jsonl.lines().enumerate() {
        // The two manifest records are long; show the start of each line.
        println!("  record {}: {}", index + 1, start(line, 170));
    }

    // Tamper with a line in memory: the setpoint the agent commanded (65)
    // is rewritten to 95 in the `write` record. The line still parses, and
    // the record's own hash still travels with it — but it no longer
    // matches the content, so `from_jsonl` refuses the whole log.
    let tampered = jsonl.replacen("{\"Float\":65.0}", "{\"Float\":95.0}", 1);
    assert_ne!(
        tampered, jsonl,
        "the write record was not found to tamper with"
    );
    match AuditLog::<MockMHS>::from_jsonl(&tampered) {
        Ok(_) => println!("TAMPERED LOG WAS LOADED — this must never happen"),
        Err(AuditError::HashMismatch { seq }) => {
            println!("tampered log refused: record {seq} does not match its hash")
        }
        Err(error) => println!("tampered log refused: {error}"),
    }
    // The untouched log loads back and verifies.
    let reloaded = AuditLog::<MockMHS>::from_jsonl(&jsonl)?;
    println!(
        "untouched log loaded back: {} records",
        reloaded.records().len()
    );
    Ok(())
}

/// The first `chars` characters of `line`, with an ellipsis if it was cut.
#[cfg(feature = "audit")]
fn start(line: &str, chars: usize) -> String {
    match line.char_indices().nth(chars) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line.to_string(),
    }
}
