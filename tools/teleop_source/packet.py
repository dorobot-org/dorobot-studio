"""Wire contract for `dviz/<robot_id>/teleop/right_arm`.

One place that knows the packet shape, the joint order, the Nano joint limits
and the gripper percent mapping. `publish.py` builds packets with it, `bridge.py`
validates them with it, and the tests in `test_teleop_source.py` pin both sides
to `docs/NANO_RIGHT_ARM_TELEOP.md` and to `runtime/src/teleop.rs`.

Nothing here talks to Zenoh, a serial port or a socket, so it is importable
without any of those installed.
"""
from __future__ import annotations

import json
import math

VERSION = 1

# `teleop::parse` accepts a sequence up to 2**53 (the largest integer a float
# holds exactly) and truncates a fractional value with `as u64`. A larger number
# is rejected there, so it must be rejected here too: forwarding it would make
# the bridge count an "invalid" packet on the runtime side while reporting a
# successful send.
MAX_SEQUENCE = 2**53
KIND = "leader_joints"
KIND_RATES = "right_arm_rates"
ENTITY = "teleop/right_arm"

# Leader joint order, identical to `control::SO101_JOINTS` in the runtime.
JOINTS = (
    "shoulder_pan",
    "shoulder_lift",
    "elbow_flex",
    "wrist_flex",
    "wrist_roll",
    "gripper",
)

# The Nano joints they drive, in the same order (`teleop::NANO_RIGHT_JOINTS`).
NANO_JOINTS = (
    "right_j1_yaw",
    "right_j2_pitch",
    "right_j3_pitch",
    "right_j4_pitch",
    "right_j5_roll",
    "right_j6_gripper",
)

# Largest angle the runtime accepts, radians (`teleop::MAX_JOINT_RAD`).
MAX_RAD = 10.0

# `data/adora_nano/adora_nano.urdf`: the five right-arm joints are bounded at
# +-2.618 rad; the gripper is asymmetric, so a percentage needs a real range and
# not a symmetric guess.
ARM_LIMIT = 2.618
GRIPPER_RANGE = (-0.3, 0.8771)

ROBOT_ID_CHARS = set("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-.:")


class Invalid(Exception):
    """A packet or robot id that the contract rejects."""


def key(robot_id: str) -> str:
    """The Zenoh key expression, validated like `runtime/nav-bridge` does."""
    if not robot_id or len(robot_id) > 64 or any(c not in ROBOT_ID_CHARS for c in robot_id):
        raise Invalid(f"invalid robot id (1-64 of A-Z a-z 0-9 _ - . :): {robot_id!r}")
    return f"dviz/{robot_id}/{ENTITY}"


def limits() -> tuple[tuple[float, float], ...]:
    """Per-joint `(low, high)` for the six leader joints, in radians."""
    return (
        (-ARM_LIMIT, ARM_LIMIT),
        (-ARM_LIMIT, ARM_LIMIT),
        (-ARM_LIMIT, ARM_LIMIT),
        (-ARM_LIMIT, ARM_LIMIT),
        (-ARM_LIMIT, ARM_LIMIT),
        GRIPPER_RANGE,
    )


def gripper_from_percent(percent: float, invert: bool = False) -> float:
    """Leader gripper percentage (0 = closed, 100 = open) to Nano gripper radians.

    LeRobot reports `gripper.pos` as a percentage of its calibrated travel, which
    is not an angle. The Nano gripper's own range is asymmetric, so this is a
    linear map onto `GRIPPER_RANGE`, not a unit conversion.
    """
    if not math.isfinite(percent):
        raise Invalid("gripper percentage is not finite")
    low, high = GRIPPER_RANGE
    fraction = min(max(percent, 0.0), 100.0) / 100.0
    if invert:
        fraction = 1.0 - fraction
    return low + fraction * (high - low)


def joints_from_action(action, invert_gripper: bool = False, degrees: bool = True) -> list[float]:
    """Leader reading to six radians.

    `action` is what `SO101Leader.get_action(use_degrees=True)` returns: a mapping
    with one entry per joint name, whose `.pos` (or the value itself) is degrees
    for the five arm joints and a percentage for the gripper. With
    `degrees=False` the arm values are passed through as radians.
    """
    values = []
    for name in JOINTS:
        if name not in action:
            raise Invalid(f"leader action is missing {name!r}")
        raw = action[name]
        pos = getattr(raw, "pos", raw)
        try:
            pos = float(pos)
        except (TypeError, ValueError) as error:
            raise Invalid(f"leader joint {name!r} is not a number: {raw!r}") from error
        if not math.isfinite(pos):
            raise Invalid(f"leader joint {name!r} is not finite")
        if name == "gripper":
            values.append(gripper_from_percent(pos, invert=invert_gripper))
        else:
            values.append(math.radians(pos) if degrees else pos)
    return values


def from_leader_values(values, invert_gripper: bool = False) -> list[float]:
    """Six raw leader values (degrees for the arm, percent for the gripper).

    This is the shape `SO101Leader.get_action()` returns once `use_degrees=True`
    is in the config: `[shoulder_pan.pos, ..., gripper.pos]`. The gripper is a
    percentage of travel, not an angle, so it goes through `gripper_from_percent`.
    """
    values = list(values)
    if len(values) != len(JOINTS):
        raise Invalid(f"expected {len(JOINTS)} leader values, got {len(values)}")
    out = []
    for name, value in zip(JOINTS, values):
        value = float(value)
        if not math.isfinite(value):
            raise Invalid(f"leader joint {name!r} is not finite")
        if name == "gripper":
            out.append(gripper_from_percent(value, invert=invert_gripper))
        else:
            out.append(math.radians(value))
    return out


def clamp_joints(values) -> list[float]:
    """Clamp to the Nano limits; the runtime clamps again after its own mapping."""
    values = list(values)
    if len(values) != len(JOINTS):
        raise Invalid(f"expected {len(JOINTS)} joints, got {len(values)}")
    out = []
    for value, (low, high) in zip(values, limits()):
        if not math.isfinite(value) or abs(value) > MAX_RAD:
            raise Invalid(f"joint value out of range: {value}")
        out.append(min(max(value, low), high))
    return out


def build(
    sequence: int,
    joints,
    source: str = "so101-leader",
    calibration: str | None = None,
    stamp_ns: int | None = None,
) -> bytes:
    """One packet, as UTF-8 JSON bytes, ready for `put`."""
    if isinstance(sequence, bool) or not isinstance(sequence, int) or sequence < 0:
        raise Invalid(f"sequence must be a non-negative integer, got {sequence!r}")
    packet = {
        "version": VERSION,
        "kind": KIND,
        "source": source,
        "sequence": sequence,
        "joints": clamp_joints(joints),
    }
    if stamp_ns is not None:
        packet["stamp_ns"] = int(stamp_ns)
    if calibration is not None:
        packet["calibration"] = calibration
    return json.dumps(packet, separators=(",", ":")).encode("utf-8")


def build_rates(
    sequence: int,
    rates,
    enabled: bool = True,
    source: str = "f710-pad",
    stamp_ns: int | None = None,
) -> bytes:
    """One rate packet: six right-arm rates in rad/s plus an enable flag.

    A gamepad has no absolute pose to publish. Sending `[0]*6`-relative absolute
    targets would drag whatever pose the arm already holds towards zero, and
    would keep commanding absolute angles after the operator let go. Rates are
    integrated by the PC against the targets the simulation holds right now, so
    `enabled=False` is a plain "hold here".
    """
    if isinstance(sequence, bool) or not isinstance(sequence, int) or sequence < 0:
        raise Invalid(f"sequence must be a non-negative integer, got {sequence!r}")
    values = list(rates)
    if len(values) != len(JOINTS):
        raise Invalid(f"expected {len(JOINTS)} rates, got {len(values)}")
    checked = []
    for value in _finite(values):
        if abs(value) > MAX_RAD:
            raise Invalid(f"rate out of range ({value} rad/s, limit +-{MAX_RAD})")
        checked.append(value)
    packet = {
        "version": VERSION,
        "kind": KIND_RATES,
        "source": source,
        "sequence": sequence,
        "enabled": bool(enabled),
        "rates": checked,
    }
    if stamp_ns is not None:
        packet["stamp_ns"] = int(stamp_ns)
    return json.dumps(packet, separators=(",", ":")).encode("utf-8")


def validate(payload: bytes) -> dict:
    """Parse and check a received packet; raises `Invalid` with the reason.

    Mirrors `teleop::parse`: same version, both kinds, six values in either the
    array or the named form, same finiteness and range rules. A bridge that
    forwards a packet this accepts is forwarding one the runtime will accept.
    """
    try:
        packet = json.loads(payload.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise Invalid(f"packet is not UTF-8 JSON: {error}") from error
    if not isinstance(packet, dict):
        raise Invalid("packet is not a JSON object")
    if packet.get("version") != VERSION:
        raise Invalid(f"unsupported teleop version {packet.get('version')!r}")
    kind = packet.get("kind")
    if kind not in (KIND, KIND_RATES):
        raise Invalid(f"unexpected teleop kind {kind!r} (want {KIND} or {KIND_RATES})")
    # Same vectors as `teleop::parse_sequence`: whole numbers only, zero or
    # more, at most 2**53. The range test comes before `isfinite` on purpose —
    # a Python integer can be too large to convert to a float at all
    # (`10**400` raises `OverflowError`), and a huge negative integer would hit
    # that before the `< 0` test.
    sequence = packet.get("sequence")
    if isinstance(sequence, bool) or not isinstance(sequence, (int, float)):
        raise Invalid("missing or non-numeric sequence")
    if isinstance(sequence, float) and not math.isfinite(sequence):
        raise Invalid(f"invalid sequence {sequence!r}")
    if sequence < 0:
        raise Invalid(f"invalid sequence {sequence!r} (must be zero or more)")
    if sequence > MAX_SEQUENCE:
        raise Invalid(f"sequence {sequence!r} is above {MAX_SEQUENCE}")
    if isinstance(sequence, float) and not sequence.is_integer():
        raise Invalid(f"invalid sequence {sequence!r} (must be a whole number)")
    if kind == KIND_RATES:
        _validate_rates(packet)
    else:
        _validate_joints(packet)
    return packet


def _validate_joints(packet: dict) -> None:
    joints = packet.get("joints")
    positions = packet.get("positions")
    if (joints is None) == (positions is None):
        raise Invalid("exactly one of joints / positions is required")
    if joints is not None:
        if not isinstance(joints, list) or len(joints) != len(JOINTS):
            raise Invalid(f"expected {len(JOINTS)} joints")
        values = joints
    else:
        if not isinstance(positions, dict) or len(positions) != len(JOINTS):
            raise Invalid(f"expected {len(JOINTS)} named joints")
        try:
            values = [positions[name] for name in JOINTS]
        except KeyError as error:
            raise Invalid(f"positions is missing {error.args[0]!r}") from error
    # Only the contract's own bound is a rejection here. A leader value outside
    # the Nano limits is legal on the wire: the runtime clamps it after its gain
    # and offset, and so must this check, or the bridge would drop packets the
    # runtime accepts. `outside_limits` reports those separately.
    for value in _finite(values):
        if abs(value) > MAX_RAD:
            raise Invalid(f"joint value out of range ({value} rad, limit +-{MAX_RAD})")


def _validate_rates(packet: dict) -> None:
    """A pad sample: six rates in rad/s and an enable flag, never a pose."""
    if packet.get("joints") is not None or packet.get("positions") is not None:
        raise Invalid("a rates packet must not carry joints or positions")
    rates = packet.get("rates")
    if not isinstance(rates, list) or len(rates) != len(JOINTS):
        raise Invalid(f"expected {len(JOINTS)} rates")
    enabled = packet.get("enabled", True)
    if not isinstance(enabled, bool):
        raise Invalid(f"enabled must be a JSON boolean, got {enabled!r}")
    for value in _finite(rates):
        if abs(value) > MAX_RAD:
            raise Invalid(f"rate out of range ({value} rad/s, limit +-{MAX_RAD})")


def outside_limits(packet: dict) -> list[str]:
    """Names of joints this packet asks for beyond the Nano limits (clamped)."""
    if packet.get("kind") == KIND_RATES:
        return []  # rates move a target; they never state an out-of-range pose
    joints = packet.get("joints")
    values = joints if joints is not None else [packet["positions"][n] for n in JOINTS]
    clamped = []
    for name, value, (low, high) in zip(JOINTS, values, limits()):
        if not low <= value <= high:
            clamped.append(f"{name}={value:.3f} -> [{low}, {high}]")
    return clamped


def _finite(values):
    out = []
    for value in values:
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            raise Invalid(f"joint value is not a number: {value!r}")
        if not math.isfinite(value):
            raise Invalid("joint value is not finite")
        out.append(float(value))
    return out
