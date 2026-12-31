//! The `mcp` command: the transport as an MCP server on stdio.
//!
//! The server itself lives in the library (`quilt_mhs::mcp`); this is the
//! one place the CLI names it. Nothing an agent can reach offers fault
//! injection: `McpServer::new` has no setting for it and no tool calls
//! `disturb`, so the client is handed over as it is.

use quilt_mhs::mhs::client::MhsClient;
use std::io;

/// Serve `client` as an MCP server, reading JSON-RPC from stdin and
/// writing to stdout until end of input. Nothing else may be written to
/// stdout while this runs.
pub fn serve(client: Box<dyn MhsClient>) -> io::Result<()> {
    let mut server = quilt_mhs::mcp::McpServer::new(client);
    server.serve(io::stdin().lock(), io::stdout().lock())
}
