# quilt-mhs-cli

The `quilt-mhs` command: drive a Model Hardware Standard (MHS) transport
from a shell, serve one to other languages and to agents, and check a
transport against the conformance suite. It is the command-line face of
the [`quilt-mhs`][lib] library; the project, what is real about it and
what is still an assumption, and its security model are documented in
the [repository][repo] ([README][readme], [SECURITY.md][security]).

Everything below runs against the built-in mock lab — six simulated
devices, no hardware, no SDK — and nothing is remembered from one
command to the next.

## Install

```sh
cargo install quilt-mhs-cli    # needs Rust 1.85 or newer
```

## Five commands

```sh
quilt-mhs discover
# ["mock-arm-01","mock-incubator-01","mock-laser-01", ...]

quilt-mhs read mock-thermal-01 bath.temperature
# {"device":"mock-thermal-01","channel":"bath.temperature","value":22.0,"t":0.0}

quilt-mhs write mock-thermal-01 bath.setpoint 65     # accepted
quilt-mhs write mock-thermal-01 bath.setpoint 150    # refused, exit status 1
# {"error":{"kind":"safety_violation","message":"safety violation on ..."}}

quilt-mhs conformance    # C1..C17 against the transport; exit status 1 on a failure

quilt-mhs serve          # the wire protocol on stdin/stdout, one JSON line per request
quilt-mhs mcp            # the same transport as MCP tools, for an agent harness
```

Every command prints one JSON document on stdout, or a JSON error on
stderr with exit status 1. The device, not the CLI, enforces every limit,
and a refused write changes nothing. Also: `manifest`, `program <file>`,
`abort <device> --reason <text>`, `grant`, `release`, `preflight`,
`tick <dt>`, `run <scenario>` (scenario files are in the repository's
[`examples/`][examples]), and `--help`. Other transports:
`--device <spec.json>...` hosts JSON-described devices;
`--wire <command>...` talks the wire protocol to a subprocess.

## Before pointing it at anything real

- `serve --allow-faults` answers `disturb` requests, which set a channel
  **without** asking the device's envelope. Simulators and operator
  consoles only: never with real hardware, never where an agent can reach
  it. `mcp` never exposes fault injection.
- `--wire` runs the command you name as a child process and trusts its
  answers. Only point it at a server you trust.
- `serve` and `mcp` have no authentication: anyone who can start the
  process, or write to its stdin, can command everything it serves. They
  are for a local subprocess, not a network socket.
- `conformance` aborts a device and writes under a grant. Run it against
  a simulator or a bench device, never a production machine.

License: Apache-2.0 ([LICENSE][license]).

[lib]: https://crates.io/crates/quilt-mhs
[repo]: https://github.com/SuperInstance/quilt-mhs
[readme]: https://github.com/SuperInstance/quilt-mhs#readme
[security]: https://github.com/SuperInstance/quilt-mhs/blob/main/SECURITY.md
[examples]: https://github.com/SuperInstance/quilt-mhs/tree/main/examples
[license]: https://github.com/SuperInstance/quilt-mhs/blob/main/LICENSE
