//! Load a scenario from a JSON file and run it against the mock lab.
//!
//! Run it: `cargo run -p quilt-mhs --example scenario`
//!
//! A scenario is a typed list of quilt opcodes and MHS primitives with
//! expectations — the executable cookbook behind the `examples/*.json`
//! files at the repo root. The first step that fails stops the run and
//! fails the scenario, so a scenario that stops passing is a visible
//! failure rather than a document that went stale.
//!
//! This one is `laser_lock.json`: a mechanical bump unlocks the laser
//! (`disturb` — the world acting on a channel without asking the envelope),
//! the controller sees the lock error, sheds the current, recentres the
//! piezo and ramps the current back as a code file the device runs itself.

use quilt_mhs::mhs::scenario::{self, Scenario};
use quilt_mhs::mhs::types::{MhsError, MhsResult};
use std::path::Path;

fn main() -> MhsResult<()> {
    // Relative to the crate, baked in at compile time, so the example runs
    // from any working directory.
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/laser_lock.json");
    let scenario: Scenario = scenario::load(&path)?;
    println!("{}", scenario.description);

    // A fresh adapter for the transport the file names (`"transport":
    // "mock"` builds a new mock lab), so every run starts from the same
    // state. A scenario already loaded runs against any adapter with `run`.
    let mut adapter = scenario::adapter_for(scenario.transport)?;
    let report = scenario::run(&mut adapter, &scenario);
    println!("\n{report}");

    // The report is data: a failing scenario is an error, not a print.
    if !report.passed {
        return Err(MhsError::Transport(format!("{} failed", scenario.name)));
    }
    Ok(())
}
