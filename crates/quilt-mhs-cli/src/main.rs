//! The `quilt-mhs` command-line interface: drive any MHS transport from
//! a shell, serve one over stdio, run scenarios and conformance.

// Same rule as the library: no unsafe code.
#![forbid(unsafe_code)]
//!
//! `main` is the whole story in one screen: parse the command line,
//! build the transport, run the command, and turn the outcome into an
//! exit status. What each piece accepts is in [`cli`], where it prints
//! is in [`output`], and how a failure reads is in [`error`].
//!
//! ```text
//! exit status 0   the command did what was asked
//! exit status 1   the transport refused, or a check, a program or a
//!                 scenario did not do what was asked
//! exit status 2   the command line cannot be parsed, or mixes options
//!                 that do not go together
//! ```

mod cli;
mod error;
mod json;
mod mcp;
mod output;
mod program;
mod transport;
mod value;

use cli::{Cli, Cmd, Transport};
use json::SampleJson;
use output::Out;
use quilt_mhs::mhs::client::MhsClient;
use quilt_mhs::mhs::conformance;
use quilt_mhs::mhs::scenario;
use quilt_mhs::mhs::types::{MhsError, MhsResult};
use quilt_mhs::mhs::wire::WireServer;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

/// Why a command stopped: the transport refused (an [`MhsError`], with a
/// kind a script can switch on) or a stream could not be written.
enum Failure {
    /// The transport, a file or a subprocess said no.
    Mhs(MhsError),
    /// stdout (or, for a server, stdin) failed.
    Io(io::Error),
}

impl From<MhsError> for Failure {
    fn from(error: MhsError) -> Self {
        Failure::Mhs(error)
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Failure::Io(error)
    }
}

fn main() -> ExitCode {
    let cli = Cli::from_env();
    let out = Out::new(cli.pretty, cli.quiet);
    match run(&cli, &out) {
        Ok(code) => ExitCode::from(code),
        Err(Failure::Mhs(error)) => {
            eprintln!("{}", error::report(&error));
            ExitCode::from(1)
        }
        // The reader went away (`quilt-mhs manifest dev | head -1`, or a
        // client that closed the pipe). There is nobody left to tell.
        Err(Failure::Io(e)) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::from(1),
        Err(Failure::Io(e)) => {
            eprintln!(
                "{}",
                error::report(&MhsError::Transport(format!("io: {e}")))
            );
            ExitCode::from(1)
        }
    }
}

/// The transport a server hands over: built from the flags, then checked.
///
/// A one-shot command drives a transport and reports what it says; a
/// SERVED transport is one a peer will trust, so it is validated first and
/// refused at startup if any device it names publishes a manifest that
/// would not be served ([`transport::validated`]).
fn served(flags: &Transport) -> MhsResult<Box<dyn MhsClient>> {
    let mut client = transport::build(flags)?;
    transport::validated(client.as_mut())?;
    Ok(client)
}

/// Run one command; the exit status it ends with.
fn run(cli: &Cli, out: &Out) -> Result<u8, Failure> {
    // The transport flags are global, so they may be split around the
    // command; clap can only see a conflict within one of the two.
    let given = cli.transport.given();
    if given.len() > 1 {
        usage_error(&format!(
            "the argument `{}` cannot be used with `{}`: only one transport flag may be given",
            given[0],
            given[1..].join("`, `")
        ));
    }
    // Three commands do not make calls of their own: a scenario runs on
    // the transport its file names, and the two servers hand the
    // transport over to a protocol loop.
    match &cli.command {
        Cmd::Run { scenario } => return run_scenario(cli, scenario, out),
        Cmd::Mcp => return ok(mcp::serve(served(&cli.transport)?)),
        Cmd::Serve { allow_faults } => {
            return ok(serve(served(&cli.transport)?, *allow_faults));
        }
        _ => {}
    }

    let mut client = transport::build(&cli.transport)?;
    match &cli.command {
        Cmd::Discover => ok(out.json(&client.discover()?)),
        Cmd::Manifest { device } => ok(out.json(&client.manifest(device)?)),
        Cmd::Read { device, channel } => {
            ok(out.json(&SampleJson::from(&client.read(device, channel)?)))
        }
        Cmd::Write {
            device,
            channel,
            value,
        } => ok(out.written(&SampleJson::from(&client.write(
            device,
            channel,
            value::parse(value)?,
        )?))),
        Cmd::Program { file } => {
            let commands = program::ProgramFile::load(file)?.commands(file)?;
            let receipt = client.run_program(commands)?;
            // --quiet silences the receipt, never the reason a program
            // stopped: an incomplete program must still say why on stderr.
            if !receipt.completed && out.is_quiet() {
                let why = receipt
                    .abort_reason
                    .clone()
                    .unwrap_or_else(|| "program did not complete".to_string());
                eprintln!(
                    "{}",
                    serde_json::json!({ "error": { "kind": "program_incomplete", "message": why,
                        "accepted_steps": receipt.accepted_steps } })
                );
            }
            ok(out.written(&receipt)).map(|_| u8::from(!receipt.completed))
        }
        Cmd::Abort { device, reason } => ok(out.written(&client.abort(device, reason)?)),
        Cmd::Grant { device, channel } => ok(out.written(&client.hold_grant(device, channel)?)),
        Cmd::Release { device, channel } => {
            ok(out.written(&client.release_grant(device, channel)?))
        }
        Cmd::Preflight {
            device,
            channel,
            value,
        } => ok(out.json(&client.preflight(device, channel, value::parse(value)?)?)),
        Cmd::Tick { dt } => ok(out.written(&client.poll(*dt)?)),
        Cmd::Conformance => {
            let results = conformance::run_conformance(client.as_mut());
            out.text(&conformance::report(&results))?;
            Ok(u8::from(!conformance::all_pass(&results)))
        }
        Cmd::Run { .. } | Cmd::Serve { .. } | Cmd::Mcp => unreachable!("handled above"),
    }
}

/// Something that ended, as an exit status: 0 when it ended well.
fn ok(ended: io::Result<()>) -> Result<u8, Failure> {
    ended.map(|()| 0).map_err(Failure::Io)
}

/// `run <SCENARIO>`: the scenario's own adapter, on the transport its
/// file names. The transport flags are refused here rather than
/// silently ignored — `--wire` next to `run` reads as "replay this
/// file over there", and the run would not do that.
fn run_scenario(cli: &Cli, path: &Path, out: &Out) -> Result<u8, Failure> {
    let given = cli.transport.given();
    if !given.is_empty() {
        usage_error(&format!(
            "the argument `{}` cannot be used with `run`: a scenario runs on the \
             transport its file names (its `transport` member)",
            given.join("`, `")
        ));
    }
    let report = scenario::run_file(path)?;
    out.text(&format!("{report}\n"))?;
    Ok(u8::from(!report.passed))
}

/// `serve`: the wire protocol on stdio. Nothing else is ever written to
/// stdout here.
fn serve(client: Box<dyn MhsClient>, allow_faults: bool) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    if allow_faults {
        WireServer::with_faults(client).serve(stdin.lock(), stdout.lock())
    } else {
        WireServer::new(client).serve(stdin.lock(), stdout.lock())
    }
}

/// A command line that parsed but does not hold together: reported the
/// way clap reports one, and exit status 2.
fn usage_error(message: &str) -> ! {
    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "error: {message}");
    let _ = writeln!(stderr, "\nFor more information, try '--help'.");
    std::process::exit(2)
}
