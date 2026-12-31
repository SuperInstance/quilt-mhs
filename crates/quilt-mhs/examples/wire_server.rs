//! Serve the mock lab over the wire protocol on stdin/stdout, so that this
//! process IS a transport: any language that can write a line of JSON can
//! drive the lab through it.
//!
//! Run it: `cargo run -p quilt-mhs --example wire_server`
//!
//! The protocol is newline-delimited JSON: one request object per line on
//! stdin, one response object per line on stdout, and nothing else on
//! stdout. Try it by typing a line and pressing enter (the second request
//! is refused by the device and answered with an error):
//!
//! ```text
//! {"id":1,"method":"discover","params":{}}
//! {"id":2,"method":"write","params":{"device":"mock-thermal-01","channel":"bath.setpoint","value":250.0}}
//! ```
//!
//! `wire_client.rs` spawns this process and drives it with a `WireClient`.
//! The server is built with `WireServer::new`, which refuses `disturb`:
//! fault injection is for simulators and operator consoles, never for a
//! server an agent can reach.

use quilt_mhs::mhs::wire::WireServer;
use quilt_mhs::MockMHS;
use std::io;

fn main() -> io::Result<()> {
    // A note for the human at the terminal. It goes to stderr on purpose:
    // stdout is the protocol channel and a client parses every byte of it.
    eprintln!("wire server: the mock lab is listening on stdin; end input (Ctrl-D) to stop");
    let stdin = io::stdin();
    let stdout = io::stdout();
    // Serve until end of input: read a line, answer it, flush, repeat.
    WireServer::new(MockMHS::new()).serve(stdin.lock(), stdout.lock())
}
