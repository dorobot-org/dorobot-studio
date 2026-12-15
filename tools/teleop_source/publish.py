#!/usr/bin/env python3
"""Publish right-arm teleop samples to `dviz/<robot_id>/teleop/right_arm`.

Three inputs, two packet kinds:

  so101   a calibrated SO-101 master arm through LeRobot's read-only interface
          (`SO101Leader.get_action(use_degrees=True)`); nothing is written to the
          leader's motors. Sends `leader_joints`: an absolute pose.
  f710    a Logitech F710 read through evdev. Sends `right_arm_rates`: six rates
          plus an enable flag, because a pad has no pose to report. The PC
          integrates them against the targets the simulation already holds.
  script  a fixed sine sweep (`leader_joints`), so a PC-side bridge can be
          verified with no hardware attached

Usage:
  python3 publish.py --robot-id nano-pc --mode client --connect tcp/127.0.0.1:7448 so101 --port /dev/ttyACM0 --id leader1
  python3 publish.py --robot-id nano-pc --mode client --connect tcp/127.0.0.1:7448 f710 --device /dev/input/event5
  python3 publish.py --robot-id nano-pc script --seconds 5

Multicast scouting is off, so two independent publishers do not discover each
other by accident. Endpoints are explicit and scheme-qualified (`tcp/`): join an
existing session with `--mode client --connect tcp/HOST:PORT`, or open one with
`--mode peer --listen tcp/HOST:PORT`.
"""
from __future__ import annotations

import argparse
import errno
import math
import sys
import time

import packet


class Sample:
    """One thing to publish: absolute joints, or a right-arm rate plus enable.

    `kind == "joints"` is an absolute leader pose; `kind == "rates"` is a rate
    command that the PC integrates against the pose the simulation currently
    holds. A rate sample carries `enabled`, so a released enable reads as "hold
    here" rather than as a position command.
    """

    __slots__ = ("kind", "values", "enabled")

    def __init__(self, kind, values, enabled=True):
        self.kind, self.values, self.enabled = kind, list(values), enabled


def zenoh_session(zenoh, args):
    config = zenoh.Config()
    config.insert_json5("mode", f'"{args.mode}"')
    endpoints = [f'"{e}"' for e in args.listen]
    config.insert_json5("listen/endpoints", "[" + ",".join(endpoints) + "]")
    if args.connect:
        config.insert_json5("connect/endpoints", "[" + ",".join(f'"{c}"' for c in args.connect) + "]")
    # Scouting stays off so a lab PC never joins an unrelated session on the LAN.
    config.insert_json5("scouting/multicast/enabled", "false")
    return zenoh.open(config)


def publisher(zenoh, session, args):
    congestion = zenoh.CongestionControl.DROP if hasattr(zenoh, "CongestionControl") else None
    kwargs = {"congestion_control": congestion} if congestion is not None else {}
    return session.declare_publisher(packet.key(args.robot_id), **kwargs)


# ---------------------------------------------------------------- inputs


def script_input(args):
    """Deterministic sweep: exercises every joint without any hardware."""
    index = 0
    while True:
        phase = index / args.rate
        amplitude = 0.35
        joints = [
            amplitude * math.sin(phase * 0.5),
            -amplitude * math.sin(phase * 0.4 + 0.5),
            amplitude * math.sin(phase * 0.3 + 1.0),
            -amplitude * math.sin(phase * 0.6 + 1.5),
            amplitude * math.sin(phase * 0.2),
            packet.gripper_from_percent(50 + 45 * math.sin(phase * 0.7)),
        ]
        yield index, Sample("joints", joints)
        index += 1


def _leader_classes():
    """The LeRobot classes, imported lazily so tests can substitute fakes."""
    from lerobot.teleoperators.so_leader import SO101Leader, SO101LeaderConfig

    return SO101Leader, SO101LeaderConfig


def open_leader(args):
    """Open the SO-101 leader read-only.

    LeRobot's own `connect()` with calibration checks off looks harmless but is
    not: in 0.7 it calls `configure()`, which writes torque-enable and
    operating-mode registers to every servo. A teleop source must never write to a leader, so
    this opens the same bus underneath the leader object instead:

        leader.bus.connect()   -> no `configure()`, no register writes
        leader.is_calibrated   -> the saved calibration still has to match
        leader.get_action()    -> a plain read per sample

    and closes with `leader.bus.disconnect(disable_torque=False)` so the arm is
    not left limp by a stopped publisher.

    The import path, the `use_degrees` config field and the six-axis calibration
    check are the ones `tools/nexus_workflow/capture.py` already uses.
    """
    try:
        SO101Leader, SO101LeaderConfig = _leader_classes()
    except ModuleNotFoundError as error:
        sys.exit(
            f"LeRobot is not importable ({error}). Install it on the machine that owns the "
            "leader arm; see tools/teleop_source/README.md."
        )
    leader = SO101Leader(
        SO101LeaderConfig(
            port=str(args.port),
            id=args.id,
            calibration_dir=args.calibration_dir,
            use_degrees=True,
        )
    )
    if set(leader.calibration) != set(packet.JOINTS):
        sys.exit("Saved leader calibration must contain all six SO-101 axes")
    bus = getattr(leader, "bus", None)
    if bus is None or not hasattr(bus, "connect"):
        sys.exit(
            "This LeRobot build does not expose SO101Leader.bus; refusing to fall back to "
            "the leader's own connect(), which writes torque and mode registers to the servos"
        )
    bus.connect()
    try:
        if not leader.is_calibrated:
            raise SystemExit("The connected SO-101 leader does not match the saved calibration")
    except BaseException:
        _close_leader(leader, bus)
        raise
    return leader, bus


def _close_leader(leader, bus):
    """Close the read-only connection without disabling the leader's torque."""
    bus.disconnect(disable_torque=False)


def so101_input(args):
    """Read-only LeRobot leader. No motor writes, no calibration changes."""
    leader, bus = open_leader(args)
    try:
        index = 0
        while True:
            # `get_action()` takes no arguments: the unit choice lives in the
            # config, and it returns `{joint.pos: value}` for the six axes.
            positions = leader.get_action()
            values = [float(positions[f"{name}.pos"]) for name in packet.JOINTS]
            joints = packet.from_leader_values(values, invert_gripper=args.invert_gripper)
            yield index, Sample("joints", joints)
            index += 1
    finally:
        _close_leader(leader, bus)


def f710_input(args):
    """F710 sticks as rate commands, integrated here into joint targets.

    The pad is not absolute, so this integrates it into targets and publishes
    those; the PC side then treats a pad exactly like a leader arm. The axis and
    button mapping is the one the runtime's own F710 path uses
    (`control::Mapper`, "Right arm" mode), so the same stick moves the same joint
    whether the pad is plugged into the PC or into the board:

      left  X → j1 yaw     left  Y → j2 pitch (pushed away raises it)
      right X → j4 pitch   right Y → j3 pitch (pushed away raises it)
      D-pad left/right → j5 roll
      B / A (east / south) → gripper close / open
      left trigger held → enabled; released → hold, never release the arm
      Start → stop publishing
    """
    try:
        import evdev
        from evdev import ecodes
    except ModuleNotFoundError as error:
        sys.exit(f"evdev is not importable ({error}): pip install 'evdev==1.7.1'")
    device = evdev.InputDevice(args.device)
    return pad_input(device, ecodes, args)


def pad_input(device, ecodes, args):
    """The publisher body, with the device injected so a fake pad can drive it.

    `evdev.InputDevice` is already non-blocking, so a read with no events raises
    `BlockingIOError`/`EAGAIN`; that is the normal idle case and the last axis
    values are reused so the output rate stays honest. An `OSError` that is not
    `EAGAIN` means the pad was unplugged, and then publishing stops.

    Emits rate samples, not absolute targets. A pad has no pose, so integrating
    here would have to start from an invented `[0]*6` and would then drag the
    arm's current pose towards zero, and keep commanding absolute angles after
    the operator let go. The PC integrates the rates against the targets the
    simulation actually holds, so releasing the enable just holds.
    """
    axes: dict[int, int] = {}
    buttons: dict[int, int] = {}
    tick = 1.0 / args.rate
    started = time.monotonic()
    index = 0
    while True:
        if args.seconds and time.monotonic() - started > args.seconds:
            return
        stop = False
        try:
            for event in device.read():
                if event.type == ecodes.EV_KEY:
                    buttons[event.code] = event.value
                    if event.code == ecodes.BTN_START and event.value:
                        stop = True
                elif event.type == ecodes.EV_ABS:
                    axes[event.code] = event.value
        except BlockingIOError:
            pass  # no events this tick: publish the cached stick positions
        except OSError as error:
            if error.errno == errno.EAGAIN:
                pass
            else:
                sys.exit(f"the F710 disappeared ({error}); the right arm is held by the PC timeout")
        if stop:
            return

        def stick(code):
            return _stick(axes.get(code, 0), 32768, args.deadzone)

        # In X mode LB is BTN_TL and the D-pad is an ABS_HAT0X axis, not buttons.
        enabled = bool(buttons.get(ecodes.BTN_TL, 0)) or axes.get(ecodes.ABS_Z, 0) > 64
        hat = axes.get(ecodes.ABS_HAT0X, 0)
        left = 1 if hat < -64 else 0
        right = 1 if hat > 64 else 0
        close = 1 if buttons.get(ecodes.BTN_EAST, 0) else 0
        open_ = 1 if buttons.get(ecodes.BTN_SOUTH, 0) else 0
        # The same joint order and signs as `control::Mapper`'s right-arm mode
        # (0.3 rad/s joints, 0.5 rad/s gripper), so a pad on the PC moves the
        # arm exactly as a pad on the board would.
        rates = [
            stick(ecodes.ABS_X) * args.rate_joint,
            -stick(ecodes.ABS_Y) * args.rate_joint,
            -stick(ecodes.ABS_RY) * args.rate_joint,
            stick(ecodes.ABS_RX) * args.rate_joint,
            float(right - left) * args.rate_joint,
            float(close - open_) * args.rate_gripper,
        ]
        # Released: publish zero rates with `enabled=False`. Nothing is
        # commanded, and the PC holds the pose it already has.
        yield index, Sample("rates", rates if enabled else [0.0] * 6, enabled)
        index += 1
        time.sleep(tick)


def _stick(raw: int, full: float, deadzone: float) -> float:
    value = max(-1.0, min(1.0, raw / full))
    return 0.0 if abs(value) < deadzone else value


# ---------------------------------------------------------------- main


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("input", choices=["so101", "f710", "script"], help="where the joints come from")
    parser.add_argument("--robot-id", default="nano-pc", help="robot id in the Zenoh key (default nano-pc)")
    parser.add_argument("--rate", type=float, default=30.0, help="publish rate, Hz (default 30)")
    parser.add_argument("--source", default=None, help="label echoed into progress.json")
    parser.add_argument("--calibration", default=None, help="free label for the calibration in force")
    parser.add_argument("--sequence-start", type=int, default=0, help="first sequence number")
    parser.add_argument("--mode", choices=["peer", "client"], default="peer", help="Zenoh session mode")
    parser.add_argument("--listen", action="append", default=[], help="Zenoh listen endpoint, repeatable")
    parser.add_argument("--connect", action="append", default=[], help="Zenoh connect endpoint, repeatable")
    parser.add_argument("--seconds", type=float, default=0.0, help="stop after N seconds (0: run until Ctrl-C)")
    parser.add_argument("--port", default="/dev/ttyACM0", help="so101: serial port of the leader")
    parser.add_argument("--id", default=None, help="so101: LeRobot calibration id of the leader")
    parser.add_argument(
        "--calibration-dir",
        default=None,
        help="so101: folder holding <id>.json (LeRobot's calibration_dir)",
    )
    parser.add_argument("--invert-gripper", action="store_true", help="so101: flip the gripper percentage")
    parser.add_argument("--device", default="/dev/input/event0", help="f710: evdev event device")
    parser.add_argument("--deadzone", type=float, default=0.12, help="f710: stick deadzone, 0-1")
    parser.add_argument(
        "--rate-joint", type=float, default=0.3, help="f710: full-stick joint rate, rad/s (runtime default 0.3)"
    )
    parser.add_argument(
        "--rate-gripper", type=float, default=0.5, help="f710: gripper rate, rad/s (runtime default 0.5)"
    )
    args = parser.parse_args(argv)

    try:
        packet.key(args.robot_id)  # fail before opening a session
    except packet.Invalid as error:
        sys.exit(str(error))
    if args.rate <= 0:
        parser.error("--rate must be positive")
    source = args.source or {"so101": "so101-leader", "f710": "f710-pad", "script": "script"}[args.input]

    try:
        import zenoh
    except ModuleNotFoundError:
        sys.exit("zenoh is not installed: pip install eclipse-zenoh (see docs/NANO_RIGHT_ARM_TELEOP.md)")
    session = zenoh_session(zenoh, args)
    pub = publisher(zenoh, session, args)
    inputs = {"so101": so101_input, "f710": f710_input, "script": script_input}[args.input](args)

    started = time.monotonic()
    sent = 0
    deadline = args.seconds
    try:
        for index, sample in inputs:
            if deadline and time.monotonic() - started > deadline:
                break
            sequence = args.sequence_start + index
            if sample.kind == "rates":
                payload = packet.build_rates(
                    sequence, sample.values, enabled=sample.enabled, source=source,
                    stamp_ns=time.monotonic_ns(),
                )
            else:
                payload = packet.build(
                    sequence,
                    sample.values,
                    source=source,
                    calibration=args.calibration,
                    stamp_ns=time.monotonic_ns(),
                )
            pub.put(payload)
            sent += 1
            if args.rate:
                # Pace against wall time so a slow input cannot burst.
                due = started + sent / args.rate
                delay = due - time.monotonic()
                if delay > 0:
                    time.sleep(delay)
    except KeyboardInterrupt:
        pass
    finally:
        print(f"{packet.key(args.robot_id)}: {sent} packets, last sequence {args.sequence_start + max(sent - 1, 0)}")
        session.close()


if __name__ == "__main__":
    main()
