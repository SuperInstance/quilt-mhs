"""A reference client for the quilt-mhs wire protocol, in plain Python 3.

The protocol (the normative text is crates/quilt-mhs/src/mhs/wire.rs):
  Framing   UTF-8, one JSON object per line, each line ends with "\n".
  Request   {"id": 1, "method": "write", "params": {...}}. A null or absent
            id makes it a notification: acted on, never answered (a line
            that is not a request object at all is answered with id null).
  Response  {"id": 1, "ok": true, "result": <json>} or
            {"id": 1, "ok": false, "error": {"kind", "message", "detail"}},
            one line per request, echoing its id — or id null when the
            request's id could not be read. This is not JSON-RPC.
  Methods   discover {} | manifest {device} | read {device, channel}
            | write {device, channel, value} | run_program {steps: [...]}
            | abort {device, reason} | hold_grant {device, channel}
            | release_grant {device, channel} | poll {dt}
            | preflight {device, channel, value}
            | disturb {device, channel, value}.
            Parameters are snake_case and exactly the ones listed.
  Values    A JSON scalar only (number, string, boolean, null), never an
            object such as {"Float": 65}. Spelling is kept: 65 is an integer
            and 65.0 a float on the device. For `poll` only, NaN and the
            infinities are sent as the strings "nan", "inf" and "-inf".
  Errors    kind is one of unknown, safety_violation, grant_required,
            aborted, bad_value, not_monotonic, transport (the device's),
            bad_request, method_not_found, forbidden (the server's). Never
            retry a safety_violation, grant_required or aborted write as is.
  Faults    disturb sets a channel without asking the safety envelope. A
            server started without fault injection answers "forbidden"; a
            transport facing real hardware never implements it, and no
            agent should ever be handed a server that does.

Usage:
    mhs = Mhs(["quilt-mhs", "serve"])
    print(mhs.read("mock-thermal-01", "bath.temperature"))
    mhs.close()
"""

import json
import math
import subprocess
import sys


class MhsError(Exception):
    """A refusal from the server: `kind` to switch on, `message` to read."""

    def __init__(self, kind, message):
        super().__init__(f"{kind}: {message}")
        self.kind = kind
        self.message = message


class Mhs:
    """A client over a wire-protocol server run as a subprocess."""

    def __init__(self, command):
        self._process = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            text=True, encoding="utf-8",
        )
        self._next_id = 1

    def discover(self):
        """The device ids this transport can reach."""
        return self._call("discover", {})

    def manifest(self, device):
        """One device's manifest, as the device declares it."""
        return self._call("manifest", {"device": device})

    def read(self, device, channel):
        """One channel's current sample; reads are pure."""
        return self._call("read", {"device": device, "channel": channel})

    def write(self, device, channel, value):
        """Write one channel; the device enforces its own envelope."""
        return self._call("write", {"device": device, "channel": channel, "value": value})

    def run_program(self, steps):
        """Run [{"device", "channel", "value"}, ...] in order; all steps or abort."""
        return self._call("run_program", {"steps": steps})

    def abort(self, device, reason):
        """Latch a device against further writes until an operator clears it."""
        return self._call("abort", {"device": device, "reason": reason})

    def hold_grant(self, device, channel):
        """Hold the interlock on a destructive channel."""
        return self._call("hold_grant", {"device": device, "channel": channel})

    def release_grant(self, device, channel):
        """Release the interlock on a destructive channel."""
        return self._call("release_grant", {"device": device, "channel": channel})

    def poll(self, dt):
        """Advance the device clock by `dt` seconds; returns the new clock."""
        if not math.isfinite(dt):
            dt = "nan" if math.isnan(dt) else ("inf" if dt > 0 else "-inf")
        return self._call("poll", {"dt": dt})

    def disturb(self, device, channel, value):
        """Fault injection (operators only): set a channel without asking the
        envelope. Raises MhsError("forbidden") unless the server was started
        with fault injection allowed."""
        return self._call("disturb", {"device": device, "channel": channel, "value": value})

    def close(self):
        """End the input; the server exits once it has answered everything."""
        self._process.stdin.close()
        self._process.wait()

    def _call(self, method, params):
        """One request line out, one response line back."""
        request_id = self._next_id
        self._next_id += 1
        self._process.stdin.write(
            json.dumps({"id": request_id, "method": method, "params": params}) + "\n"
        )
        self._process.stdin.flush()
        line = self._process.stdout.readline()
        if not line:
            raise MhsError("transport", f"the server closed the pipe before answering `{method}`")
        try:
            response = json.loads(line)
        except ValueError as e:
            raise MhsError("transport", f"the server's answer is not JSON: {e}") from None
        if not isinstance(response, dict):
            raise MhsError("transport", "the server's answer is not a JSON object")
        if response.get("id") != request_id:
            # A server that could not read the request answers with id null
            # and a bad_request; surface its reason rather than the id.
            error = response.get("error") or {}
            raise MhsError("transport",
                           f"answer id {response.get('id')} to request {request_id}"
                           + (f": {error.get('message')}" if error else ""))
        if not response.get("ok"):
            error = response.get("error")
            if not isinstance(error, dict):
                raise MhsError("transport", "the server returned an error without an object")
            raise MhsError(error.get("kind", "transport"),
                           error.get("message", "the server returned an error without a message"))
        if "result" not in response:
            raise MhsError("transport",
                           f"a successful answer to `{method}` carried no result")
        return response["result"]


def main(argv):
    """A demo session against a served mock lab; one JSON line per step.

    The server is `quilt-mhs serve` unless `--serve-command <word>...` names
    another one, e.g. `mhs.py --serve-command ./target/debug/quilt-mhs serve`.
    """
    if argv[:1] == ["--serve-command"]:
        serve_command = argv[1:]
    elif argv:
        sys.exit(f"usage: {sys.argv[0]} [--serve-command <word>...]")
    else:
        serve_command = ["quilt-mhs", "serve"]
    if not serve_command:
        sys.exit("usage: --serve-command needs the server's command line")
    mhs = Mhs(serve_command)
    try:
        steps = [
            ("discover", lambda: mhs.discover()),
            ("read", lambda: mhs.read("mock-thermal-01", "bath.temperature")),
            ("write", lambda: mhs.write("mock-thermal-01", "bath.setpoint", 65)),
            ("poll", lambda: mhs.poll(30)),
            ("read", lambda: mhs.read("mock-thermal-01", "bath.temperature")),
            ("abort", lambda: mhs.abort("mock-thermal-01", "demo: session over")),
        ]
        for name, step in steps:
            print(json.dumps({"step": name, "result": step()}))
    finally:
        mhs.close()


if __name__ == "__main__":
    main(sys.argv[1:])
