//! Drive a wire server in another process with `WireClient`.
//!
//! Run it: `cargo run -p quilt-mhs --example wire_client`
//!
//! The client spawns the `wire_server` example as a child process and
//! talks to it over the child's stdin and stdout. Every `MhsClient` method
//! is one request line and one response line, and an error comes back as
//! the same error the device produced — variant and payload — because the
//! server sends the error itself in the response.
//!
//! # Finding the server binary
//!
//! `env!("CARGO_BIN_EXE_..")` only exists for integration tests and bins,
//! not for examples, so the client looks for the server itself. It first
//! tries the `wire_server` binary next to its own executable, which is
//! where `cargo test` and `cargo build --example wire_server` put it. If
//! that file is missing, it falls back to `cargo run --example
//! wire_server`: that works from anywhere inside the source tree, but it
//! costs a cargo invocation (about a second when nothing needs building,
//! much longer when something does) and prints cargo's progress to stderr —
//! never to stdout, which carries the protocol.

use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::types::{MhsError, MhsValue, Sample};
use quilt_mhs::mhs::wire::{SampleJson, WireClient};
use std::fmt::Display;
use std::io::BufReader;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

/// One printed line: a label, then what happened.
fn say(label: &str, value: impl Display) {
    println!("{label:<20} -> {value}");
}

/// The server example's binary, if it sits next to this executable.
fn sibling_server() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let name = if cfg!(windows) {
        "wire_server.exe"
    } else {
        "wire_server"
    };
    let path = exe.parent()?.join(name);
    path.is_file().then_some(path)
}

/// Start the server with its stdin and stdout wired to pipes this process
/// holds the other end of.
fn spawn_server() -> std::io::Result<Child> {
    let mut command = match sibling_server() {
        Some(binary) => Command::new(binary),
        None => {
            eprintln!("wire_client: no wire_server binary next to me; falling back to `cargo run`");
            let mut cargo = Command::new("cargo");
            cargo.args(["run", "--quiet", "--example", "wire_server"]);
            // Baked in at compile time, so the fallback works from any
            // working directory (as long as the source tree exists).
            cargo.current_dir(env!("CARGO_MANIFEST_DIR"));
            cargo
        }
    };
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()
}

/// A sample as it crossed the wire: the public `SampleJson` spelling,
/// with `value` as a plain scalar rather than `{"Float": 65.0}`.
fn as_json(sample: &Sample) -> String {
    serde_json::to_string(&SampleJson::from(sample)).unwrap_or_default()
}

fn main() -> Result<(), MhsError> {
    let mut child = spawn_server()?;

    // The client reads responses from the child's stdout and writes
    // requests to the child's stdin. It is strictly stop-and-wait.
    let mut client = WireClient::new(
        BufReader::new(child.stdout.take().expect("stdout is piped")),
        child.stdin.take().expect("stdin is piped"),
    );
    let bath = "mock-thermal-01".to_string();

    say("discover", format!("{:?}", client.discover()?));
    let sample = client.read(&bath, "bath.temperature")?;
    say("read temperature", as_json(&sample));
    let sample = client.write(&bath, "bath.setpoint", MhsValue::Float(65.0))?;
    say("write setpoint 65", as_json(&sample));
    say(
        "poll 10 s",
        format!("device clock at {} s", client.poll(10.0)?),
    );
    let sample = client.read(&bath, "bath.temperature")?;
    say("read temperature", as_json(&sample));
    // The envelope is enforced on the server's side, and the refusal comes
    // back over the pipe as the error the device produced.
    let refused = client.write(&bath, "bath.setpoint", MhsValue::Float(150.0));
    say("write setpoint 150", refused.unwrap_err());

    // Dropping the client closes the child's stdin; the server reads end of
    // input and exits cleanly.
    drop(client);
    say("server exited", child.wait()?);
    Ok(())
}
