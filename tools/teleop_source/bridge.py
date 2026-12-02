#!/usr/bin/env python3
"""Forward `dviz/<robot_id>/teleop/right_arm` to the runtime's local socket.

The runtime (`dorobot-nano-runtime sim --teleop so101`) binds a Unix datagram
socket, by default `<run>/teleop.sock`. This process subscribes with Zenoh,
keeps the newest packet and writes it there. It is deliberately dumb: no
filtering beyond the wire contract, no smoothing, no ordering tricks beyond
dropping stale sequences — the runtime already rate-limits and clamps.

Usage:
  python3 tools/teleop_source/bridge.py --robot-id nano-pc \
      --socket ~/.local/share/dorobot-studio/runs/studio-123/teleop.sock

  # board publishes, PC connects to it
  python3 tools/teleop_source/bridge.py --robot-id nano-pc --socket /path/teleop.sock \
      --mode client --connect tcp/192.168.1.50:7447
"""
from __future__ import annotations

import argparse
import os
import socket
import sys
import time

import packet


def open_socket(path: str):
    """A datagram socket aimed at the runtime, or a clear error."""
    if not os.path.exists(path):
        sys.exit(f"teleop socket does not exist: {path} (is the simulation running with --teleop so101?)")
    client = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
    try:
        client.connect(path)
    except OSError as error:
        client.close()
        sys.exit(f"cannot reach {path}: {error}")
    return client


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
    parser.add_argument("--socket", required=True, help="the runtime's teleop.sock")
    parser.add_argument("--mode", choices=["peer", "client"], default="peer")
    parser.add_argument("--listen", action="append", default=[])
    parser.add_argument("--connect", action="append", default=[])
    parser.add_argument("--verbose", action="store_true", help="print every accepted sample")
    args = parser.parse_args(argv)

    key = packet.key(args.robot_id)
    sink = open_socket(args.socket)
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
    counts = {"accepted": 0, "stale": 0, "invalid": 0}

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
        try:
            sink.send(payload)
        except OSError as error:
            # The runtime stopped or restarted; report once and keep listening.
            counts["invalid"] += 1
            print(f"send failed: {error}", file=sys.stderr)
            return
        counts["accepted"] += 1
        clamped = packet.outside_limits(parsed)
        if clamped:
            print(f"clamped by the runtime: {', '.join(clamped)}", file=sys.stderr)
        if args.verbose or counts["accepted"] % 30 == 1:
            print(
                f"seq {parsed['sequence']} source {parsed.get('source', '-')} "
                f"accepted {counts['accepted']} stale {counts['stale']} invalid {counts['invalid']}"
            )

    subscriber = session.declare_subscriber(key, on_sample)
    print(f"bridging {key} -> {args.socket} (Ctrl-C to stop)")
    try:
        while True:
            time.sleep(1.0)
    except KeyboardInterrupt:
        pass
    finally:
        subscriber.undeclare()
        session.close()
        sink.close()


if __name__ == "__main__":
    main()
