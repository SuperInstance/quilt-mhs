//! Building the transport the flags select.
//!
//! - none, or `--mock`: the built-in six-device mock lab
//!   ([`MockMHS::new`]);
//! - `--device <FILE>...`: a lab hosting the device each file describes,
//!   loaded with [`load_lab`] (which loads each file with `load_device`
//!   and validates its manifest before anything is served);
//! - `--wire <COMMAND>...`: a subprocess speaking the wire protocol on
//!   its stdin/stdout, driven through a [`WireClient`]. The server's
//!   stderr is inherited, so its own diagnostics reach the terminal.

use crate::cli::Transport;
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::file::load_lab;
use quilt_mhs::mhs::mock::MockMHS;
use quilt_mhs::mhs::types::{MhsError, MhsResult};
use quilt_mhs::mhs::wire::WireClient;
use std::io::{BufReader, BufWriter};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};

/// The client end of a pipe to a wire server run as a subprocess.
type SubprocessClient = WireClient<BufReader<ChildStdout>, BufWriter<ChildStdin>>;

/// The transport the flags select, as a client every command can drive.
pub fn build(flags: &Transport) -> MhsResult<Box<dyn MhsClient>> {
    if !flags.wire.is_empty() {
        return Ok(Box::new(spawn_server(&flags.wire)?));
    }
    if !flags.device.is_empty() {
        return Ok(Box::new(load_lab(&flags.device)?));
    }
    Ok(Box::new(MockMHS::new()))
}

/// Check a transport before this process SERVES it: every device it names
/// must publish a manifest that validates.
///
/// `serve` and `mcp` hand the transport to a peer that trusts the manifest
/// it reads, and `--wire` hands this process whatever its child declares —
/// the one transport nothing in [`build`] has ever checked. A device whose
/// writable channels are unbounded, or whose boolean declares no park
/// value, is exactly the device that must not be served, so the check runs
/// at startup and names the device it refused.
///
/// What this proves is consistency, not honesty: a manifest that validates
/// can still describe a device that lies. That is what the conformance
/// suite is for.
pub fn validated(client: &mut dyn MhsClient) -> MhsResult<()> {
    for device in client.discover()? {
        client.manifest(&device)?.validate().map_err(|e| {
            MhsError::Transport(format!("{device} publishes an invalid manifest: {e}"))
        })?;
    }
    Ok(())
}

/// Start the wire server `words` name and connect to it.
///
/// The words are joined and split on whitespace, so `--wire quilt-mhs
/// serve` and `--wire "quilt-mhs serve"` name the same command; there is
/// no shell, so nothing else is interpreted. The server reads requests
/// on its stdin until this process exits and closes it.
fn spawn_server(words: &[String]) -> MhsResult<SubprocessClient> {
    let line = words.join(" ");
    let mut words = line.split_whitespace();
    let program = words
        .next()
        .ok_or_else(|| MhsError::Transport("the wire command is empty".to_string()))?;
    let mut child = Command::new(program)
        .args(words)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| MhsError::Transport(format!("cannot start `{line}`: io: {e}")))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| MhsError::Transport(format!("`{line}`: its stdin is not a pipe")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| MhsError::Transport(format!("`{line}`: its stdout is not a pipe")))?;
    Ok(WireClient::new(
        BufReader::new(stdout),
        BufWriter::new(stdin),
    ))
}
