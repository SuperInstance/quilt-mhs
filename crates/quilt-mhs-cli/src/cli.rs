//! The command-line surface: what `quilt-mhs` accepts, in the order a
//! reader meets it — the global options, then one variant per command.
//!
//! Every command prints one JSON document on stdout (compact unless
//! `--pretty`; nothing at all under `--quiet` when the command changes the
//! device), or the plain text the library produces (`conformance`,
//! `run`). A failure is one JSON object on stderr, `{"error": {"kind",
//! "message"}}`, and exit status 1; a command line clap refuses is exit
//! status 2.
//!
//! The transport flags are global options, so they may come before or
//! after the command. `--device` and `--wire` take every word after
//! them, and nothing in a line like `--wire quilt-mhs serve discover`
//! says where the server's command line ends and the command begins, so
//! [`Cli::from_env`] settles that first: see [`transport_flags_last`].

use clap::{CommandFactory, Parser, Subcommand};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// How the help of every command names the transport flags.
pub const TRANSPORT_FLAGS: &str = "--mock (the default), --device <FILE>... or --wire <COMMAND>...";

/// What every command's help says about state: the transport is built
/// per command, so nothing carries over from one command to the next.
const NOTHING_IS_REMEMBERED: &str = "Every command builds its transport afresh — the mock lab \
     and the devices loaded from files start again, and `--wire` starts its server again — so \
     nothing is remembered from one command to the next. To keep state between commands, do \
     several things in one code file (`program`) or one scenario (`run`), or serve one lab \
     behind a socket (`socat UNIX-LISTEN:/tmp/mhs.sock,fork EXEC:'quilt-mhs serve'`) and \
     connect each command to it (`--wire 'socat - UNIX-CONNECT:/tmp/mhs.sock'`).";

/// What the help of `--device` and `--wire` says about where they go;
/// each flag adds its own examples.
const TAKES_EVERY_WORD_AFTER_IT: &str = "It takes every word after it, up to \
     the command, so write it before the command or last on the line; between a \
     command and its arguments it would take those arguments for its own";

/// The `--help` text of a command that runs on the transport the flags
/// select: what it does, what else is worth knowing, and the flags.
fn on_transport(what: &str, detail: &str) -> String {
    format!("{what}\n\n{detail}\n\nTransport: {TRANSPORT_FLAGS}, given before or after the command (see `quilt-mhs --help`).")
}

/// Everything on the command line.
#[derive(Debug, Parser)]
#[command(
    name = "quilt-mhs",
    version,
    about = "Drive a Model Hardware Standard transport from a shell",
    long_about = format!(
        "Drive a Model Hardware Standard transport from a shell: read and \
         write channels, run code files and scenarios, check a transport \
         against the conformance suite, and serve one to other languages.\n\n\
         Every command answers with one JSON document on stdout, or with \
         the text the library produces for `conformance` and `run`. A \
         failure is one JSON object on stderr, {{\"error\": {{\"kind\", \
         \"message\"}}}}, and exit status 1; a command line that cannot be \
         parsed is exit status 2.\n\n{state}",
        state = NOTHING_IS_REMEMBERED
    ),
    subcommand_required = true,
    arg_required_else_help = true
)]
pub struct Cli {
    /// Which transport the commands talk to.
    #[command(flatten)]
    pub transport: Transport,
    /// Pretty-print JSON output
    #[arg(long, global = true)]
    pub pretty: bool,
    /// Print nothing for commands that change the device (write, program,
    /// abort, grant, release, tick); a failure still goes to stderr
    #[arg(long, global = true)]
    pub quiet: bool,
    /// The command to run.
    #[command(subcommand)]
    pub command: Cmd,
}

impl Cli {
    /// Parse the process's arguments. A command line clap refuses is
    /// reported by clap and exits with status 2.
    pub fn from_env() -> Self {
        Cli::parse_from(transport_flags_last(std::env::args_os().collect()))
    }
}

/// The transport flags. At most one may be given; none means `--mock`.
/// "At most one" is checked by `main` once the line is parsed, because
/// the flags are global: one may come before the command and another
/// after it, and clap checks conflicts only within one command.
///
/// The ids differ from the long names because the flags are global: clap
/// copies them into every command, and a command's own `<DEVICE>`
/// positional must not share an id with `--device`.
#[derive(Debug, Default, clap::Args)]
pub struct Transport {
    /// Use the built-in six-device mock lab (the default when no
    /// transport flag is given)
    #[arg(long, global = true)]
    pub mock: bool,
    /// Host the device each JSON device spec file describes, instead of
    /// the mock lab.
    #[arg(
        long,
        global = true,
        id = "device_files",
        value_name = "FILE",
        num_args = 1..,
        help = "Host the device each JSON device spec file describes, instead of the mock lab",
        long_help = format!(
            "Host the device each JSON device spec file describes, instead of the mock lab: \
             several files are several devices, and the format is \
             `examples/devices/thermal-bath.json`. {TAKES_EVERY_WORD_AFTER_IT} \
             (`--device bath.json discover`, or `read dev chan --device bath.json`)."
        )
    )]
    pub device: Vec<PathBuf>,
    /// Talk the wire protocol to a subprocess instead of hosting devices
    /// in this process.
    #[arg(
        long,
        global = true,
        id = "wire_command",
        value_name = "COMMAND",
        num_args = 1..,
        allow_hyphen_values = true,
        help = "Talk the wire protocol to a subprocess instead of hosting devices in this process",
        long_help = format!(
            "Talk the wire protocol to a subprocess instead of hosting devices in this \
             process, so that any language can be the transport. COMMAND is the server's \
             command line, split on whitespace: there is no shell, so nothing is quoted or \
             expanded, and the server's stderr is inherited (it mixes with this \
             command's one JSON error object on stderr), and a server whose command line has a space in an argument needs a \
             wrapper script. {TAKES_EVERY_WORD_AFTER_IT} (`--wire quilt-mhs serve \
             discover` runs `discover` against the server `quilt-mhs serve`; so does \
             `discover --wire quilt-mhs serve`)."
        )
    )]
    pub wire: Vec<String>,
}

impl Transport {
    /// The transport flags that were given, in the order the usage line
    /// names them; empty for the default.
    pub fn given(&self) -> Vec<&'static str> {
        let mut given = Vec::new();
        if self.mock {
            given.push("--mock");
        }
        if !self.device.is_empty() {
            given.push("--device");
        }
        if !self.wire.is_empty() {
            given.push("--wire");
        }
        given
    }
}

/// The commands.
#[derive(Debug, Subcommand)]
pub enum Cmd {
    /// List the devices the transport can reach
    #[command(long_about = on_transport(
        "List the devices the transport can reach, as a JSON array of \
         their device ids in alphabetical order.",
        "This is the first call to make against an unknown transport: \
         every other command names a device by one of these ids."
    ))]
    Discover,

    /// Print one device's manifest
    #[command(long_about = on_transport(
        "Print one device's manifest — its identity, its channels with \
         their units and declared ranges, the limits it enforces and its \
         tags — as JSON.",
        "The manifest is the device's own claim. A device loaded from a \
         file and the mock lab are validated before they are served; a \
         transport you do not control may declare anything, so read the \
         ranges before you write."
    ))]
    Manifest {
        /// The device to describe (its device id)
        #[arg(value_name = "DEVICE")]
        device: String,
    },

    /// Read one channel
    #[command(long_about = on_transport(
        "Read one channel and print the sample as JSON: the device, the \
         channel, the value and the device clock.",
        "A read is pure: it changes nothing on the device and does not \
         advance its clock. The value is plain JSON (`22.0`, `true`, \
         `\"A1\"`, `null`)."
    ))]
    Read {
        /// The device to read from
        #[arg(value_name = "DEVICE")]
        device: String,
        /// The channel to read
        #[arg(value_name = "CHANNEL")]
        channel: String,
    },

    /// Write one channel
    #[command(long_about = on_transport(
        "Write one channel and print the resulting sample as JSON.",
        "VALUE is read as JSON first: `65` is an integer, `65.5` a float, \
         `true` a boolean, `\"hot\"` a string, `null` no value. Only text \
         that is not valid JSON is taken for a bare-word string, so `hot` \
         and `\"hot\"` are the same string. Arrays and objects are not \
         values. The device enforces its own envelope and a refused write \
         changes nothing: the error says why (`safety_violation`, \
         `bad_value`, `grant_required`, `aborted`)."
    ))]
    Write {
        /// The device to write to
        #[arg(value_name = "DEVICE")]
        device: String,
        /// The channel to write
        #[arg(value_name = "CHANNEL")]
        channel: String,
        /// The value to write: JSON, or a bare word
        #[arg(value_name = "VALUE", allow_hyphen_values = true)]
        value: String,
    },

    /// Run a code file
    #[command(long_about = on_transport(
        "Run a code file — a program of writes the device runs itself, \
         all or abort — and print the receipt as JSON.",
        "The file is a JSON object, `{\"steps\": [{\"device\", \"channel\", \
         \"value\"}...]}`, with values as plain JSON (`65`, `1.5`, \
         `true`, `\"A1\"`). The device runs the steps in order and stops \
         at the first it refuses; the receipt says how many it accepted \
         and why it stopped (with `--quiet`, that reason goes to stderr). \
         Exit status is 1 when the program did not complete. See \
         `examples/programs/bath_hold.json`."
    ))]
    Program {
        /// The code file to run
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },

    /// Stop one device and latch it
    #[command(long_about = on_transport(
        "Abort one device: park every writable channel at the value its \
         own envelope accepts, latch the device against further writes, and \
         print the receipt as JSON.",
        "The reason is recorded verbatim and must say why the device is \
         being stopped. A latched device refuses writes and grants until \
         an operator clears it; this command cannot clear a latch."
    ))]
    Abort {
        /// The device to abort
        #[arg(value_name = "DEVICE")]
        device: String,
        /// Why the device is being stopped (recorded verbatim; not blank)
        #[arg(long, value_name = "TEXT", required = true, value_parser = non_blank)]
        reason: String,
    },

    /// Hold the interlock on a destructive channel
    #[command(long_about = on_transport(
        "Hold the interlock grant on a destructive channel, so that \
         writes to it are accepted; prints `null`.",
        "A destructive channel refuses every write until a grant is held \
         (`grant_required`). A grant lasts until `release` or until the \
         device is aborted. The range and limit checks still apply to a \
         granted write. The grant is held by the transport: on one built \
         for this command it is gone when the command ends (see \
         `quilt-mhs --help` for how to keep a lab between commands)."
    ))]
    Grant {
        /// The device the channel lives on
        #[arg(value_name = "DEVICE")]
        device: String,
        /// The destructive channel to unlock
        #[arg(value_name = "CHANNEL")]
        channel: String,
    },

    /// Release the interlock on a destructive channel
    #[command(long_about = on_transport(
        "Release the interlock grant on a destructive channel; prints `null`.",
        "Releasing a grant that is not held changes nothing and is not an \
         error. A transport without grants refuses both `grant` and \
         `release` with `transport`."
    ))]
    Release {
        /// The device the channel lives on
        #[arg(value_name = "DEVICE")]
        device: String,
        /// The destructive channel to lock again
        #[arg(value_name = "CHANNEL")]
        channel: String,
    },

    /// Ask whether a write would be accepted, without writing
    #[command(long_about = on_transport(
        "Ask whether a write would be accepted and print the verdict as \
         JSON, without touching the device: `{\"accepted\", \
         \"violations\", \"requires_grant\"}`.",
        "VALUE is read exactly as `write` reads it. The transport answers with \
         its own check: a simulated lab runs its real envelope (a latched \
         device answers `aborted`, a rate-limited channel reports the rate \
         window); a transport that only publishes a manifest answers from \
         that. `requires_grant` reports a requirement, not a verdict."
    ))]
    Preflight {
        /// The device the channel lives on
        #[arg(value_name = "DEVICE")]
        device: String,
        /// The channel the write would target
        #[arg(value_name = "CHANNEL")]
        channel: String,
        /// The value that would be written: JSON, or a bare word
        #[arg(value_name = "VALUE", allow_hyphen_values = true)]
        value: String,
    },

    /// Advance the device clock
    #[command(long_about = on_transport(
        "Advance the device clock by DT seconds — running each device's \
         own control loop, so a setpoint's physical quantity moves toward \
         it — and print the new clock.",
        "DT must be a finite number greater than zero; the device refuses \
         zero, negative and non-finite values with `not_monotonic` and the \
         clock stays where it was (anything that is not a number is a usage \
         error, exit 2). The \
         was. The mock bath, for example, relaxes toward its setpoint with \
         a 20 s time constant, so `tick 60` moves it most of the way. The \
         clock belongs to the transport: on one built for this command it \
         starts at 0 every time, so `tick` on its own advances a lab that \
         nothing has written to. To see a setpoint take effect, use `run` \
         (its `tick` steps follow its writes) or `--wire` to a served lab."
    ))]
    Tick {
        /// Seconds to advance
        #[arg(value_name = "DT", allow_hyphen_values = true)]
        dt: f64,
    },

    /// Run the conformance suite against the transport
    #[command(long_about = on_transport(
        "Run the conformance suite (C1 to C17) against the transport and \
         print its table; exit status 1 when a check fails.",
        "The suite aborts a device, runs a program that fails midway and \
         writes a destructive channel under a grant. Run it against a \
         bench device or a simulator, never a production machine. A \
         check the transport cannot exercise is reported as skipped, with \
         the reason; a skip is not a pass."
    ))]
    Conformance,

    /// Run a scenario file
    #[command(long_about = format!(
        "Run a scenario — a JSON file of typed steps with expectations, \
         such as the cookbook in `examples/` — and print one line per \
         step and the verdict; exit status 1 when a step fails.\n\n\
         Transport: none of {flags}. They are refused with `run`, because \
         a scenario runs on the transport its file names in its \
         `transport` member (`mock` or `quilt_demo`) and every run starts \
         from a fresh one — which is what makes the examples reproducible.",
        flags = TRANSPORT_FLAGS
    ))]
    Run {
        /// The scenario file to run
        #[arg(value_name = "SCENARIO")]
        scenario: PathBuf,
    },

    /// Serve the transport over the wire protocol on stdin/stdout
    #[command(long_about = format!(
        "Serve the transport over the wire protocol — newline-delimited \
         JSON requests and responses on stdin and stdout — so that any \
         language that can read and write a line can drive it. Run \
         `quilt-mhs --wire <this server> <command>` to talk to it.\n\n\
         Nothing but protocol lines is ever written to stdout. The server \
         stops at end of input.\n\nTransport: {flags}, the transport that \
         is served.",
        flags = TRANSPORT_FLAGS
    ))]
    Serve {
        /// Also answer `disturb` requests (fault injection). For
        /// simulators and operator consoles only: never for a server an
        /// agent can reach
        #[arg(long)]
        allow_faults: bool,
    },

    /// Serve the transport as an MCP server on stdin/stdout
    #[command(long_about = format!(
        "Serve the transport as an MCP (Model Context Protocol) server: \
         JSON-RPC 2.0 on stdin and stdout, exposing the transport as tools \
         an agent harness can call.\n\n\
         Nothing but protocol lines is ever written to stdout. Fault \
         injection is never exposed.\n\n\
         Transport: {flags}, the transport that is served.",
        flags = TRANSPORT_FLAGS
    ))]
    Mcp,
}

/// The parser of `--reason`: any text that says something.
fn non_blank(text: &str) -> Result<String, String> {
    if text.trim().is_empty() {
        Err("the reason must say why the device is being stopped".to_string())
    } else {
        Ok(text.to_string())
    }
}

/// `--device` and `--wire` take every word after them, so when one of
/// them comes before the command nothing tells clap where its words end:
/// in `--wire quilt-mhs serve discover`, `serve` is a word of the
/// server's command line and `discover` is the command, and either
/// could be taken for the other. This settles it before clap sees the
/// line, with one rule: **a transport flag that comes before the command
/// runs up to the last word that names a command**, and it is moved
/// behind that command, where every word after it is its own.
/// `--wire quilt-mhs serve discover` becomes `discover --wire quilt-mhs
/// serve`, which is what it means.
///
/// A line that already has the command first is left alone, and so is a
/// line with no command at all (clap reports that). The rule can be
/// fooled only by a command's own argument that is spelled like a
/// command — a device called `run` — on a line where the transport flag
/// comes first; such a line is refused (`unexpected argument`) rather
/// than run as something else, and writing the flag after the command
/// avoids it.
fn transport_flags_last(args: Vec<OsString>) -> Vec<OsString> {
    let commands: Vec<String> = Cli::command()
        .get_subcommands()
        .map(|command| command.get_name().to_owned())
        .collect();
    let is_command = |arg: &OsString| {
        arg.to_str()
            .is_some_and(|arg| commands.iter().any(|c| c == arg))
    };
    let Some(flag_at) = args.iter().position(|arg| transport_flag(arg).is_some()) else {
        return args;
    };
    // The flag has to come before the command for there to be anything to
    // settle; the command is then the LAST word naming one, so that the
    // server's own command line may contain such words (`serve`).
    let Some(first_command) = args.iter().position(is_command) else {
        return args;
    };
    if flag_at > first_command {
        return args;
    }
    let Some(last_command) = (first_command..args.len())
        .rev()
        .find(|&i| is_command(&args[i]))
    else {
        return args;
    };
    let Some((flag, attached)) = transport_flag(&args[flag_at]) else {
        return args;
    };
    let mut words = Vec::new();
    words.extend(attached.map(OsString::from));
    words.extend_from_slice(&args[flag_at + 1..last_command]);
    let mut rest = args[..flag_at].to_vec();
    rest.extend_from_slice(&args[last_command..]);
    rest.push(OsString::from(flag));
    rest.extend(words);
    rest
}

/// The transport flag `arg` spells — `--wire` or `--device`, alone or
/// with an attached value (`--wire=x`) — and the attached value, if any.
fn transport_flag(arg: &OsStr) -> Option<(&'static str, Option<&str>)> {
    let text = arg.to_str()?;
    ["--wire", "--device"].iter().find_map(|flag| {
        if text == *flag {
            Some((*flag, None))
        } else {
            text.strip_prefix(&format!("{flag}="))
                .map(|value| (*flag, Some(value)))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::transport_flags_last;
    use std::ffi::OsString;

    fn line(args: &[&str]) -> Vec<String> {
        transport_flags_last(args.iter().map(OsString::from).collect())
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_transport_flag_before_the_command_moves_behind_it() {
        assert_eq!(
            line(&["--wire", "quilt-mhs", "serve", "discover"]),
            ["discover", "--wire", "quilt-mhs", "serve"]
        );
        // The LAST word naming a command is the command, so the server's
        // command line may contain such words.
        assert_eq!(
            line(&["--wire", "ssh", "lab", "serve", "read", "dev", "chan"]),
            ["read", "dev", "chan", "--wire", "ssh", "lab", "serve"]
        );
        assert_eq!(
            line(&["--device", "a.json", "b.json", "discover", "--pretty"]),
            ["discover", "--pretty", "--device", "a.json", "b.json"]
        );
        assert_eq!(
            line(&["--pretty", "--wire", "srv", "discover", "--quiet"]),
            ["--pretty", "discover", "--quiet", "--wire", "srv"]
        );
        assert_eq!(
            line(&["--wire=srv --flag", "discover"]),
            ["discover", "--wire", "srv --flag"]
        );
    }

    #[test]
    fn a_line_that_needs_nothing_is_left_alone() {
        for args in [
            vec!["discover", "--wire", "srv", "read"],
            vec!["--pretty", "discover"],
            vec!["--wire", "srv"],
            vec!["--mock", "discover"],
            vec!["--pretty", "--quiet", "tick", "10"],
        ] {
            assert_eq!(line(&args), args);
        }
    }
}
