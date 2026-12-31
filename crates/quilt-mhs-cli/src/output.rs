//! Where a command's result goes: one JSON document, or the text the
//! library produces, on stdout — and nothing at all under `--quiet` for
//! a command that changed the device.

use serde::Serialize;
use std::io::{self, Write};

/// Prints results. Built once from `--pretty` and `--quiet`.
#[derive(Debug, Clone, Copy)]
pub struct Out {
    pretty: bool,
    quiet: bool,
}

impl Out {
    /// `pretty` indents JSON; `quiet` silences every command that
    /// changes the device.
    pub fn new(pretty: bool, quiet: bool) -> Self {
        Out { pretty, quiet }
    }

    /// Print `value` as one JSON document and a newline: compact, or
    /// indented under `--pretty`. Members come out in the order the
    /// type declares them, as the crate's own JSON does.
    pub fn json<T: Serialize>(&self, value: &T) -> io::Result<()> {
        let stdout = io::stdout();
        let mut out = stdout.lock();
        if self.pretty {
            serde_json::to_writer_pretty(&mut out, value)?;
        } else {
            serde_json::to_writer(&mut out, value)?;
        }
        out.write_all(b"\n")?;
        out.flush()
    }

    /// The same, for a command that changes the device: nothing at all
    /// under `--quiet`.
    pub fn written<T: Serialize>(&self, value: &T) -> io::Result<()> {
        if self.quiet {
            Ok(())
        } else {
            self.json(value)
        }
    }

    /// Whether `--quiet` was given: commands that have something to say
    /// even when quiet (an incomplete program's reason) consult this.
    pub fn is_quiet(&self) -> bool {
        self.quiet
    }

    /// Print text the library produced (the conformance table, a
    /// scenario report) as it is, with its trailing newline.
    pub fn text(&self, text: &str) -> io::Result<()> {
        let stdout = io::stdout();
        let mut out = stdout.lock();
        out.write_all(text.as_bytes())?;
        out.flush()
    }
}
