# Examples

Runnable tours of every surface of `quilt-mhs`. Each one prints what it
does; none needs hardware, a network or a running server. Run any of them
with `cargo run -p quilt-mhs --example <name>`.

| Example | What it shows |
|---|---|
| `quickstart` | The README story: bind, effect, view, tick, a refused setpoint, forget |
| `interlocks` | A grant on a destructive channel; FORGET aborts and parks the device |
| `define_a_device` | One device built in Rust and from a JSON string, run on an empty `Lab` |
| `wire_server` | Serves the mock lab over the wire protocol on stdin/stdout |
| `wire_client` | Spawns `wire_server` and drives it with `WireClient` |
| `mcp_server` | Serves the mock lab as an MCP server on stdio |
| `scenario` | Loads and runs `examples/laser_lock.json` and prints the report |
| `preflight_and_faults` | `preflight` before and after a grant and after a latch; `disturb` breaks the laser lock |
| `federation` | Two quilt runtimes driving each other; FORGET parks the far sheet |
| `audit` | A hash-chained audit log, and a tampered line refused (`--features audit`) |

`audit` builds without the feature too, and then prints the command that
runs it with it on: `cargo run -p quilt-mhs --features audit --example audit`.
`wire_client` uses the `wire_server` binary next to its own executable
(where `cargo test` puts it) and otherwise falls back to `cargo run`.

The two servers speak only on stdin and stdout, so a request can be piped
to either of them:

    echo '{"id":1,"method":"discover","params":{}}' | cargo run -q -p quilt-mhs --example wire_server
