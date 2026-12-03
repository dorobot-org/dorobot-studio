#!/usr/bin/env python3
"""Forward `dviz/<robot_id>/teleop/right_arm` to the runtime's local socket.

The runtime (`dorobot-nano-runtime sim --teleop so101`) binds a Unix datagram
socket. This process subscribes with Zenoh, keeps the newest packet and writes
it there. It is deliberately dumb: no filtering beyond the wire contract, no
smoothing, no ordering tricks beyond dropping stale sequences — the runtime
already rate-limits and clamps.

The path matters. The runtime's default is `$TMPDIR/dorobot-teleop-<pid>.sock`,
which names the simulation *process*, so a restart binds a different path and
this process will not follow it: on the first failed send it explains that and
exits. Pass a fixed `--teleop-socket` to the runtime and the same path here, and
a restart at that path is picked up automatically.

Usage:
  python3 tools/teleop_source/bridge.py --robot-id nano-pc \
      --socket "$(jq -r .teleop.socket /tmp/nano-teleop/scene-info.json)"

  # board publishes, PC connects to it
  python3 tools/teleop_source/bridge.py --robot-id nano-pc --socket /path/teleop.sock \
      --mode client --connect tcp/192.168.1.50:7447
"""
from __future__ import annotations

import argparse
import os
import re
import socket
import sys
import time

import packet


# The runtime's default socket name. It carries the simulation's pid, so a
# restart binds a *different* path and this one never comes back.
PER_PROCESS = re.compile(r"dorobot-teleop-\d+\.sock$")
# Seconds between repeats of the same "still unreachable" notice.
NOTICE_INTERVAL = 5.0


def per_process(path: str) -> bool:
    """Whether `path` is the runtime's pid-named default."""
    return PER_PROCESS.search(os.path.basename(path)) is not None


def restart_hint(path: str) -> str:
    return (
        f"the simulation that bound {path} has stopped, and that path is per-process "
        "(dorobot-teleop-<pid>.sock), so a new run will never bind it again.\n"
        "Restart bridge.py with the path the new run reports, in its config.json "
        "(`teleop_socket`) or scene-info.json (`teleop.socket`). Passing a fixed "
        "--teleop-socket to the runtime keeps this bridge usable across restarts."
    )


def open_socket(path: str):
    """A datagram socket aimed at the runtime, or a clear error.

    Startup only: a missing path or a plain file in the way is an operator
    mistake, and exiting with the reason beats running against nothing.
    """
    if not os.path.exists(path):
        sys.exit(f"teleop socket does not exist: {path} (is the simulation running with --teleop so101? the path it binds is printed in the run's scene-info.json as teleop.socket)")
    try:
        return connect(path)
    except OSError as error:
        sys.exit(f"cannot reach {path}: {error}")


def connect(path: str):
    """A datagram socket aimed at `path`, or the `OSError` that stopped us."""
    client = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
    try:
        client.connect(path)
    except OSError:
        client.close()
        raise
    return client


class Sink:
    """The datagram socket aimed at the runtime, reopened when it restarts.

    A restarted simulation binds a new socket inode, so the socket this process
    connected to no longer reaches anyone and re-using it turns every later
    packet into a send error. What can be done about that depends on the path:

    * an explicit `--teleop-socket` is stable, so the next packet reconnects to
      it and a run that restarts under the same path resumes with no action;
    * the runtime's default `dorobot-teleop-<pid>.sock` names one process, so a
      restart cannot rebind it. Waiting would print "waiting for the simulation
      to restart" forever, so the sink records `stopped` with an explanation and
      the caller exits.

    `stopped` is a flag rather than an exception because the send happens on the
    Zenoh callback thread; raising there would end one callback and leave the
    process forwarding into nothing.

    While the runtime is away every packet returns `False`, and the caller
    counts it as undelivered rather than as malformed input.
    """

    def __init__(self, path: str):
        self.path = path
        self.client = open_socket(path)
        self.reconnects = 0
        self.lost = 0
        # Set once the path cannot come back; `main` exits with the message.
        self.stopped: str | None = None
        self._notice: float | None = None

    def send(self, payload) -> bool:
        if self.stopped is not None:
            return False
        if self.client is None and not self._reconnect():
            self.lost += 1
            return False
        try:
            self.client.send(payload)
            return True
        except OSError as error:
            self._drop()
            if not self._reconnect():
                self.lost += 1
                self._notice_once(f"send failed: {error}")
                return False
            try:
                self.client.send(payload)
                return True
            except OSError as again:
                self._drop()
                self.lost += 1
                self._notice_once(f"send failed: {again}")
                return False

    def _reconnect(self) -> bool:
        try:
            self.client = connect(self.path)
        except OSError as error:
            # The per-process default is gone for good; say so once and stop
            # rather than blocking the operator behind a log that repeats.
            if per_process(self.path):
                self.stopped = f"{restart_hint(self.path)} (last error: {error})"
                print(self.stopped, file=sys.stderr)
                return False
            self._notice_once(f"teleop socket is gone: {self.path} ({error}); waiting for the simulation to restart")
            return False
        self.reconnects += 1
        print(f"reconnected to {self.path}; reconnects {self.reconnects}", file=sys.stderr)
        self._notice = None
        return True

    def _notice_once(self, message: str):
        """Print a repeat only every [`NOTICE_INTERVAL`] seconds.

        The bridge sees ~30 packets a second, and an unreachable runtime would
        otherwise put 30 identical warnings a second in front of the one line
        the operator needs.
        """
        now = time.monotonic()
        if self._notice is None or now - self._notice >= NOTICE_INTERVAL:
            print(message, file=sys.stderr)
            self._notice = now

    def _drop(self):
        if self.client is not None:
            self.client.close()
            self.client = None

    def close(self):
        self._drop()


class Newest:
    """Newest-wins filter, matching `teleop::Source::poll`.

    A publisher that restarts begins again at sequence 0. After the runtime's
    hold timeout the previous sample is dead, so a lower number is accepted
    then; before that it is a reordered or duplicated packet and is dropped.
    """

    def __init__(self, timeout_ns: int = 250_000_000):
        self.timeout_ns = timeout_ns
        self.sequence: int | None = None
        self.at_ns = 0

    def accept(self, packet_json: dict, now_ns: int) -> bool:
        sequence = int(packet_json["sequence"])
        if self.sequence is None or sequence > self.sequence or now_ns - self.at_ns > self.timeout_ns:
            self.sequence = sequence
            self.at_ns = now_ns
            return True
        return False


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--robot-id", default="nano-pc")
    parser.add_argument(
        "--socket",
        required=True,
        help="the runtime's teleop socket: scene-info.json `teleop.socket` or "
        "config.json `teleop_socket`. A fixed --teleop-socket on the runtime "
        "survives restarts; the pid-named default does not",
    )
    parser.add_argument("--mode", choices=["peer", "client"], default="peer")
    parser.add_argument("--listen", action="append", default=[])
    parser.add_argument("--connect", action="append", default=[])
    parser.add_argument("--verbose", action="store_true", help="print every accepted sample")
    args = parser.parse_args(argv)

    key = packet.key(args.robot_id)
    sink = Sink(args.socket)
    try:
        import zenoh
    except ModuleNotFoundError:
        sink.close()
        sys.exit("zenoh is not installed: pip install eclipse-zenoh (see docs/NANO_RIGHT_ARM_TELEOP.md)")

    config = zenoh.Config()
    config.insert_json5("mode", f'"{args.mode}"')
    config.insert_json5("listen/endpoints", "[" + ",".join(f'"{e}"' for e in args.listen) + "]")
    if args.connect:
        config.insert_json5("connect/endpoints", "[" + ",".join(f'"{c}"' for c in args.connect) + "]")
    config.insert_json5("scouting/multicast/enabled", "false")
    session = zenoh.open(config)

    newest = Newest()
    counts = {"accepted": 0, "stale": 0, "invalid": 0, "undelivered": 0}

    def on_sample(sample):
        payload = bytes(sample.payload)
        try:
            parsed = packet.validate(payload)
        except packet.Invalid as error:
            counts["invalid"] += 1
            print(f"rejected: {error}", file=sys.stderr)
            return
        if not newest.accept(parsed, time.monotonic_ns()):
            counts["stale"] += 1
            return
        if not sink.send(payload):
            # The runtime stopped or restarted. This is not a bad packet, and
            # counting it as one hid an unreachable simulation behind
            # "invalid" packets that had validated fine.
            counts["undelivered"] += 1
            return
        counts["accepted"] += 1
        clamped = packet.outside_limits(parsed)
        if clamped:
            print(f"clamped by the runtime: {', '.join(clamped)}", file=sys.stderr)
        if args.verbose or counts["accepted"] % 30 == 1:
            print(
                f"seq {parsed['sequence']} source {parsed.get('source', '-')} "
                f"accepted {counts['accepted']} stale {counts['stale']} "
                f"invalid {counts['invalid']} undelivered {counts['undelivered']}"
            )

    subscriber = session.declare_subscriber(key, on_sample)
    print(f"bridging {key} -> {args.socket} (Ctrl-C to stop)")
    try:
        while sink.stopped is None:
            time.sleep(1.0)
    except KeyboardInterrupt:
        pass
    finally:
        subscriber.undeclare()
        session.close()
        sink.close()
    if sink.stopped is not None:
        # A real exit: the operator needs the new path, not a forwarder that
        # keeps consuming packets it can never deliver.
        sys.exit(sink.stopped)


if __name__ == "__main__":
    main()
