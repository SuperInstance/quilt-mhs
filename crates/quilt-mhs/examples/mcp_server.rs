//! Serve the mock lab as an MCP server on stdio: ten tools an agent harness
//! (Claude Desktop, the MCP inspector, `McpClient`) can call.
//!
//! Run it: `cargo run -p quilt-mhs --example mcp_server`
//!
//! MCP is JSON-RPC 2.0 with one message per line. Paste a request into the
//! process's stdin and it answers on stdout; it keeps serving until end of
//! input. List the tools:
//!
//! ```text
//! {"jsonrpc":"2.0","id":1,"method":"tools/list"}
//! ```
//!
//! Then call one — a setpoint the bath refuses:
//!
//! ```text
//! {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"mhs_write","arguments":{"device":"mock-thermal-01","channel":"bath.setpoint","value":150.0}}}
//! ```
//!
//! That call comes back as a tool result with `isError: true`, not as a
//! JSON-RPC error: the refusal is the device's answer, and it is what tells
//! the agent to change what it asks for. A device error is never `-32603`.
//!
//! The server writes nothing to stdout but JSON-RPC lines, because a
//! harness parses every byte of stdout as protocol; the startup note below
//! goes to stderr. There is no `mhs_disturb` tool and no way to switch one
//! on: an agent that could inject faults could step around every limit.

use quilt_mhs::mcp::McpServer;
use quilt_mhs::MockMHS;
use std::io;

fn main() -> io::Result<()> {
    // For the human at the terminal only; stdout belongs to the protocol.
    eprintln!("mcp server: quilt-mhs is listening on stdin; end input (Ctrl-D) to stop");
    let stdin = io::stdin();
    let stdout = io::stdout();
    // The server serves any `MhsClient`; the mock lab is the one transport
    // today. A wire client or an audited transport would go here instead.
    McpServer::new(MockMHS::new()).serve(stdin.lock(), stdout.lock())
}
