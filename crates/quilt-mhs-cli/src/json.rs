//! The JSON the CLI prints for the library's types.
//!
//! Most results are serialized by their own `Serialize` (a manifest, a
//! program receipt, a preflight report), so what the CLI prints is the
//! crate's own JSON for that type, members in declaration order. A
//! sample is the exception: its `value` is an `MhsValue`, whose serde
//! form is the tagged wire shape (`{"Float": 65.0}`) — right for Rust
//! callers, wrong for a shell. The CLI prints the value as plain JSON
//! (`65.0`), exactly as the wire protocol does, so a value written as
//! `65` reads back as `65`.

use quilt_mhs::mhs::types::Sample;
use serde::Serialize;

/// A sample as the CLI and the wire protocol print it: `device`,
/// `channel`, `value` (plain JSON) and `t`, in that order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SampleJson<'a> {
    /// The device the sample came from.
    pub device: &'a str,
    /// The channel that was read or written.
    pub channel: &'a str,
    /// The channel's value, as plain JSON.
    pub value: serde_json::Value,
    /// The device clock, in seconds.
    pub t: f64,
}

impl<'a> From<&'a Sample> for SampleJson<'a> {
    fn from(sample: &'a Sample) -> Self {
        SampleJson {
            device: &sample.device,
            channel: &sample.channel,
            value: sample.value.to_json(),
            t: sample.t,
        }
    }
}
