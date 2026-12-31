//! Code files for `program`.
//!
//! A code file is a JSON object with one member:
//!
//! ```json
//! { "steps": [
//!     { "device": "mock-thermal-01", "channel": "pump.duty",    "value": 50 },
//!     { "device": "mock-thermal-01", "channel": "bath.setpoint", "value": 65.0 }
//! ] }
//! ```
//!
//! Each step is one write, with its value as plain JSON (`65`, `65.0`,
//! `true`, `"A1"`), read with
//! [`MhsValue::from_json`](quilt_mhs::mhs::types::MhsValue::from_json)
//! when the program runs. The shape is the scenario runner's `program` step, so a step
//! can be copied between the two. A field is spelled exactly or the file
//! is refused, a field may not appear twice, and `steps` may not be
//! omitted; an empty `steps` list is a program that does nothing and
//! completes.

use quilt_mhs::mhs::scenario::ProgramStep;
use quilt_mhs::mhs::types::{Command, MhsError, MhsResult};
use serde::Deserialize;
use std::path::Path;

/// A code file: its steps, in the order the device runs them.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramFile {
    /// The writes, in order.
    pub steps: Vec<ProgramStep>,
}

impl ProgramFile {
    /// Read and parse the code file at `path`. Every error carries the
    /// path: a file that cannot be read, JSON that does not parse, a
    /// shape the loader does not recognise.
    pub fn load(path: &Path) -> MhsResult<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| MhsError::Transport(format!("{}: io: {e}", path.display())))?;
        serde_json::from_str(&text)
            .map_err(|e| MhsError::Transport(format!("{}: json: {e}", path.display())))
    }

    /// The steps as the commands the device runs. A step whose value is
    /// not an MHS value (an array, an object) fails here, before any
    /// step is sent, naming the step and the file.
    pub fn commands(&self, path: &Path) -> MhsResult<Vec<Command>> {
        self.steps
            .iter()
            .enumerate()
            .map(|(index, step)| {
                step.command().map_err(|e| {
                    MhsError::BadValue(format!("{}: step {index}: {e}", path.display()))
                })
            })
            .collect()
    }
}
