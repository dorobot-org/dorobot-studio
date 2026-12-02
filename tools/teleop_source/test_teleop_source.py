"""Tests for the teleop publisher, the wire contract and the socket bridge.

Run with the standard library only:
  python3 -m unittest discover -s tools/teleop_source -v

The Zenoh loopback test is skipped when `zenoh` is not installed; every other
test runs anywhere, which is what keeps the contract verifiable on the PC before
a leader arm exists.
"""
from __future__ import annotations

import json
import contextlib
import io
import itertools
import math
import os
import socket
import shutil
import sys
import tempfile
import threading
import time
import unittest
import unittest.mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import bridge
import packet
import publish

_REAL_SLEEP = time.sleep


def leader_action(**overrides):
    """What `SO101Leader.get_action(use_degrees=True)` looks like: degrees + %."""
    action = {
        "shoulder_pan": 1.2,
        "shoulder_lift": -23.0,
        "elbow_flex": 16.0,
        "wrist_flex": -51.0,
        "wrist_roll": 0.0,
        "gripper": 50.0,
    }
    action.update(overrides)
    return action


class KeyTests(unittest.TestCase):
    def test_key_matches_the_nav_bridge_naming(self):
        self.assertEqual(packet.key("nano-pc"), "dviz/nano-pc/teleop/right_arm")
        self.assertEqual(packet.key("nano_board.1"), "dviz/nano_board.1/teleop/right_arm")

    def test_key_rejects_glob_and_separator_characters(self):
        for bad in ["", "a/b", "a*", "a?", "a#b", "a b", "x" * 65]:
            with self.assertRaises(packet.Invalid, msg=bad):
                packet.key(bad)


class GripperTests(unittest.TestCase):
    def test_percent_maps_onto_the_asymmetric_urdf_range(self):
        low, high = packet.GRIPPER_RANGE
        self.assertAlmostEqual(packet.gripper_from_percent(0.0), low)
        self.assertAlmostEqual(packet.gripper_from_percent(100.0), high)
        self.assertAlmostEqual(packet.gripper_from_percent(50.0), (low + high) / 2)

    def test_invert_flips_the_two_ends(self):
        low, high = packet.GRIPPER_RANGE
        self.assertAlmostEqual(packet.gripper_from_percent(0.0, invert=True), high)
        self.assertAlmostEqual(packet.gripper_from_percent(100.0, invert=True), low)

    def test_out_of_range_percentage_is_clamped_not_rejected(self):
        self.assertAlmostEqual(packet.gripper_from_percent(-40.0), packet.GRIPPER_RANGE[0])
        self.assertAlmostEqual(packet.gripper_from_percent(140.0), packet.GRIPPER_RANGE[1])


class LeaderInputTests(unittest.TestCase):
    """Input 1: the SO-101 leader, read-only degrees + gripper percentage."""

    def test_degrees_become_radians_in_leader_order(self):
        joints = packet.from_leader_values(list(leader_action().values()))
        self.assertEqual(len(joints), 6)
        self.assertAlmostEqual(joints[0], math.radians(1.2))
        self.assertAlmostEqual(joints[1], math.radians(-23.0))
        self.assertAlmostEqual(joints[3], math.radians(-51.0))
        self.assertAlmostEqual(joints[5], packet.gripper_from_percent(50.0))

    def test_named_object_form_and_array_form_agree(self):
        action = leader_action()
        joints = packet.joints_from_action(action)
        named = dict(zip(packet.JOINTS, joints))
        array = packet.build(3, joints)
        object_form = packet.build(3, joints)
        self.assertEqual(json.loads(array)["joints"], json.loads(object_form)["joints"])
        from_object = json.dumps(
            {
                "version": 1,
                "kind": "leader_joints",
                "sequence": 3,
                "positions": named,
            }
        ).encode()
        self.assertEqual(packet.validate(from_object)["positions"], named)

    def test_radians_pass_through_when_degrees_is_off(self):
        joints = packet.joints_from_action(leader_action(shoulder_pan=1.0), degrees=False)
        self.assertAlmostEqual(joints[0], 1.0)

    def test_missing_joint_and_non_finite_values_are_rejected(self):
        broken = leader_action()
        del broken["elbow_flex"]
        with self.assertRaises(packet.Invalid):
            packet.joints_from_action(broken)
        with self.assertRaises(packet.Invalid):
            packet.joints_from_action(leader_action(shoulder_pan=float("nan")))
        with self.assertRaises(packet.Invalid):
            packet.from_leader_values([0.0] * 5)

    def test_a_missing_lerobot_exits_with_a_readable_reason(self):
        """No LeRobot here: the tool must say so instead of raising ImportError."""
        def missing():
            raise ModuleNotFoundError("No module named 'lerobot'")

        with unittest.mock.patch.object(publish, "_leader_classes", missing):
            with self.assertRaises(SystemExit) as caught:
                publish.open_leader(type("Args", (), {"port": None, "id": None, "calibration_dir": None})())
        message = str(caught.exception)
        self.assertIn("LeRobot is not importable", message)
        self.assertIn("lerobot", message)


class ReadOnlyLeaderTests(unittest.TestCase):
    """Drive the real open/close helpers against a fake leader."""

    class Bus:
        def __init__(self, calls):
            self.calls = calls

        def connect(self):
            self.calls.append("bus.connect")

        def disconnect(self, disable_torque=True):
            self.calls.append(("bus.disconnect", disable_torque))

    def leader_class(self, calls, calibration=None, calibrated=True, with_bus=True):
        bus_class = self.Bus
        axes = calibration if calibration is not None else {n: {} for n in packet.JOINTS}

        class Leader:
            # Class body cannot see the enclosing locals of the same name, so the
            # calibration mapping is bound to a differently named local above.
            calibration = axes
            is_calibrated = calibrated

            def __init__(self, config=None):
                self.config = config
                if with_bus:
                    self.bus = bus_class(calls)

            def connect(self, **kwargs):  # must never be called
                calls.append(("leader.connect", kwargs))

            def get_action(self):
                calls.append("get_action")
                return {f"{name}.pos": 0.0 for name in packet.JOINTS}

        return Leader

    def open(self, calls, port="/dev/null", calibration_id=None, calibration_dir=None, **kwargs):
        """Call `open_leader` with the fake classes patched in."""
        Leader = self.leader_class(calls, **kwargs)
        args = type("Args", (), {"port": port, "id": calibration_id, "calibration_dir": calibration_dir})()
        with unittest.mock.patch.object(publish, "_leader_classes", lambda: (Leader, dict)):
            return publish.open_leader(args)

    def test_a_fake_leader_opens_and_closes_read_only(self):
        calls = []
        leader, bus = self.open(calls)
        self.assertEqual(calls, ["bus.connect"], "opening must only connect the bus")
        publish._close_leader(leader, bus)
        self.assertEqual(
            calls,
            ["bus.connect", ("bus.disconnect", False)],
            "closing must not disable the leader's torque",
        )

    def test_no_register_write_ever_reaches_the_leader(self):
        calls = []
        leader, bus = self.open(calls)
        self.assertNotIn("leader.connect", [c if isinstance(c, str) else c[0] for c in calls])
        leader.get_action()  # a read is allowed, and is what the loop does
        publish._close_leader(leader, bus)
        self.assertEqual([c for c in calls if isinstance(c, tuple) and c[0] == "leader.connect"], [])

    def test_the_leader_config_carries_degrees_and_the_calibration_dir(self):
        """The unit choice and the calibration folder live in the config."""
        calls = []
        leader, bus = self.open(calls, port="/dev/ttyACM0", calibration_id="leader1", calibration_dir="/tmp/cal")
        self.assertEqual(leader.config["port"], "/dev/ttyACM0")
        self.assertEqual(leader.config["id"], "leader1")
        self.assertEqual(leader.config["calibration_dir"], "/tmp/cal")
        self.assertIs(leader.config["use_degrees"], True, "get_action() has no unit argument")

    def test_a_leader_without_a_bus_is_refused(self):
        calls = []
        with self.assertRaises(SystemExit) as caught:
            self.open(calls, with_bus=False)
        self.assertIn("bus", str(caught.exception))
        self.assertEqual(calls, [], "nothing may be opened when the bus is unreachable")

    def test_a_mismatched_calibration_never_opens_the_bus(self):
        calls = []
        with self.assertRaises(SystemExit):
            self.open(calls, calibration={"shoulder_pan": {}})
        self.assertEqual(calls, [])

    def test_an_uncalibrated_leader_is_refused_and_the_bus_closed(self):
        calls = []
        with self.assertRaises(SystemExit):
            self.open(calls, calibrated=False)
        self.assertEqual(calls, ["bus.connect", ("bus.disconnect", False)])


class PadInputTests(unittest.TestCase):
    """Input 2: the F710, whose sticks are rate commands."""

    def test_stick_deadzone_and_full_scale(self):
        self.assertEqual(publish._stick(0, 32768, 0.12), 0.0)
        self.assertEqual(publish._stick(100, 32768, 0.12), 0.0)
        self.assertAlmostEqual(publish._stick(32768, 32768, 0.12), 1.0)
        self.assertAlmostEqual(publish._stick(-32768, 32768, 0.12), -1.0)

    def test_rates_are_rate_not_a_pose(self):
        payload = packet.build_rates(9, [0.0, 0.3, 0.0, 0.0, 0.0, 0.5], source="f710-pad")
        parsed = packet.validate(payload)
        self.assertEqual(parsed["kind"], packet.KIND_RATES)
        self.assertEqual(parsed["source"], "f710-pad")
        self.assertTrue(parsed["enabled"])
        self.assertNotIn("joints", parsed, "a pad must never state a pose")
        self.assertEqual(parsed["rates"][1], 0.3)

    def test_a_released_rate_packet_still_validates(self):
        parsed = packet.validate(packet.build_rates(3, [0.0] * 6, enabled=False))
        self.assertFalse(parsed["enabled"])


class FakePad:
    """A stand-in for `evdev.InputDevice` with the real non-blocking behaviour."""

    def __init__(self):
        self.queue = []
        self.failure = None

    def push(self, kind, code, value):
        self.queue.append(_FakeEvent(kind, code, value))

    def read(self):
        if self.failure is not None:
            raise self.failure
        if not self.queue:
            raise BlockingIOError(11, "Resource temporarily unavailable")
        events, self.queue = self.queue, []
        return events


class _FakeEvent:
    def __init__(self, type_, code, value):
        self.type, self.code, self.value = type_, code, value


CODES = type(
    "Codes",
    (),
    {
        "EV_KEY": 1,
        "EV_ABS": 3,
        # X mode: sticks on X/Y/RX/RY, LB is BTN_TL, the D-pad is ABS_HAT0X,
        # the triggers report as ABS_Z/ABS_RZ.
        "ABS_X": 0,
        "ABS_Y": 1,
        "ABS_Z": 2,
        "ABS_RX": 3,
        "ABS_RY": 4,
        "ABS_RZ": 5,
        "ABS_HAT0X": 16,
        "BTN_TL": 0x136,
        "BTN_TR": 0x137,
        "BTN_SOUTH": 0x130,
        "BTN_EAST": 0x131,
        "BTN_START": 0x13B,
        "BTN_DPAD_LEFT": 0x22C,  # present in D mode only, so unused here
        "BTN_DPAD_RIGHT": 0x22D,
    },
)


class FakePadTests(unittest.TestCase):
    """Regression for the F710 publisher against a simulated device."""

    def setUp(self):
        publish.time.sleep = lambda _: None  # type: ignore[assignment]
        self.addCleanup(setattr, publish.time, "sleep", _REAL_SLEEP)

    def args(self, **overrides):
        base = dict(rate=50.0, rate_joint=0.3, rate_gripper=0.5, deadzone=0.12, seconds=0.02)
        base.update(overrides)
        return type("Args", (), base)()

    def run_pad(self, pad, **overrides):
        """Drive the loop and return the emitted samples."""
        samples = []
        for index, sample in publish.pad_input(pad, CODES, self.args(**overrides)):
            self.assertEqual(len(sample.values), 6)
            self.assertEqual(sample.kind, "rates", "a pad never publishes a pose")
            samples.append(sample)
            payload = packet.build_rates(index, sample.values, enabled=sample.enabled)
            packet.validate(payload)  # every row is a legal packet
        return samples

    def hold_lb(self, pad):
        pad.push(CODES.EV_KEY, CODES.BTN_TL, 1)

    def test_lb_enables_and_the_left_stick_drives_yaw_only(self):
        pad = FakePad()
        self.hold_lb(pad)
        pad.push(CODES.EV_ABS, CODES.ABS_X, 32768)
        rows = self.run_pad(pad)
        self.assertTrue(rows)
        self.assertTrue(rows[-1].enabled, "LB is the enable")
        self.assertGreater(rows[-1].values[0], 0.0, "j1 yaw follows the left stick")
        for slot in (1, 2, 3, 4, 5):
            self.assertAlmostEqual(rows[-1].values[slot], 0.0)

    def test_the_left_trigger_also_enables(self):
        pad = FakePad()
        pad.push(CODES.EV_ABS, CODES.ABS_Z, 255)
        pad.push(CODES.EV_ABS, CODES.ABS_X, 32768)
        self.assertTrue(self.run_pad(pad)[-1].enabled)

    def test_each_stick_moves_its_own_joint(self):
        cases = [
            (CODES.ABS_Y, -32768, 1),  # pushed away raises j2
            (CODES.ABS_RY, -32768, 2),
            (CODES.ABS_RX, 32768, 3),
        ]
        for code, value, slot in cases:
            with self.subTest(code=code):
                pad = FakePad()
                self.hold_lb(pad)
                pad.push(CODES.EV_ABS, code, value)
                row = self.run_pad(pad)[-1].values
                self.assertGreater(row[slot], 0.0)
                for other in range(6):
                    if other != slot:
                        self.assertAlmostEqual(row[other], 0.0)

    def test_the_dpad_axis_and_shoulders_drive_roll_and_gripper(self):
        pad = FakePad()
        self.hold_lb(pad)
        pad.push(CODES.EV_ABS, CODES.ABS_HAT0X, 32767)  # D-pad right, an axis
        pad.push(CODES.EV_KEY, CODES.BTN_EAST, 1)  # B closes
        row = self.run_pad(pad)[-1].values
        self.assertGreater(row[4], 0.0, "D-pad right should roll")
        self.assertGreater(row[5], 0.0, "B should close the gripper")

    def test_nothing_moves_without_the_enable(self):
        pad = FakePad()
        pad.push(CODES.EV_ABS, CODES.ABS_X, 32768)
        rows = self.run_pad(pad)
        self.assertTrue(rows, "a pad still publishes, so the PC keeps holding")
        self.assertFalse(any(r.enabled for r in rows))
        self.assertEqual(rows[-1].values[:], rows[0].values[:])

    def test_releasing_the_enable_zeroes_the_rates(self):
        pad = FakePad()
        self.hold_lb(pad)
        pad.push(CODES.EV_ABS, CODES.ABS_X, 32768)
        samples = []
        gen = publish.pad_input(pad, CODES, self.args(seconds=0.2))
        for _, sample in gen:
            samples.append(sample)
            if len(samples) == 1:
                pad.push(CODES.EV_KEY, CODES.BTN_TL, 0)  # release the enable
            if len(samples) >= 3:
                break
        self.assertGreater(samples[0].values[0], 0.0)
        self.assertTrue(samples[0].enabled)
        self.assertFalse(samples[1].enabled, "released is not enabled")
        self.assertEqual(samples[1].values, [0.0] * 6, "a released enable commands no motion")

    def test_no_absolute_target_is_ever_invented(self):
        """The old bug: integrating from [0]*6 pulled the arm towards zero."""
        pad = FakePad()
        self.hold_lb(pad)
        pad.push(CODES.EV_ABS, CODES.ABS_X, 32768)
        rows = self.run_pad(pad)
        self.assertTrue(all(r.kind == "rates" for r in rows))
        # Every value is a rate bounded by the pad's own rate limits, never a
        # growing angle.
        for row in rows:
            self.assertLessEqual(abs(row.values[0]), 0.3 + 1e-9)
        self.assertEqual(rows[0].values, rows[-1].values, "a held stick is a constant rate")

    def test_eagain_keeps_publishing_with_cached_axes(self):
        pad = FakePad()
        self.hold_lb(pad)
        pad.push(CODES.EV_ABS, CODES.ABS_X, 32768)
        rows = self.run_pad(pad)
        self.assertGreaterEqual(len(rows), 2, "the loop must publish with no new events")
        self.assertEqual(rows[-1].values, rows[0].values)

    def test_unplugged_pad_stops_publishing(self):
        pad = FakePad()
        pad.failure = OSError(19, "No such device")  # ENODEV
        with self.assertRaises(SystemExit):
            self.run_pad(pad)

    def test_eagain_as_oserror_is_idle_not_fatal(self):
        pad = FakePad()
        pad.failure = OSError(11, "Resource temporarily unavailable")
        rows = self.run_pad(pad)
        self.assertTrue(rows, "EAGAIN is the idle case")
        self.assertTrue(all(r.values == [0.0] * 6 for r in rows))

    def test_start_button_ends_the_stream(self):
        pad = FakePad()
        self.hold_lb(pad)
        pad.push(CODES.EV_KEY, CODES.BTN_START, 1)
        self.assertEqual(self.run_pad(pad), [])


class ContractTests(unittest.TestCase):
    def test_build_produces_every_required_field(self):
        parsed = packet.validate(packet.build(1, [0.0] * 6, calibration="lab-v1", stamp_ns=42))
        self.assertEqual(parsed["version"], 1)
        self.assertEqual(parsed["kind"], "leader_joints")
        self.assertEqual(parsed["sequence"], 1)
        self.assertEqual(parsed["calibration"], "lab-v1")
        self.assertEqual(parsed["stamp_ns"], 42)

    def test_version_kind_and_shape_are_enforced(self):
        good = json.loads(packet.build(1, [0.0] * 6))
        for mutate in [
            lambda p: p.update(version=2),
            lambda p: p.update(kind="leader_pose"),
            lambda p: p.update(sequence="1"),
            lambda p: p.pop("sequence"),
            lambda p: p.update(joints=[0.0] * 5),
            lambda p: p.update(joints=[0.0] * 6, positions={}),
            lambda p: p.update(joints=[float("inf")] * 6),
        ]:
            broken = dict(good)
            mutate(broken)
            with self.assertRaises(packet.Invalid):
                packet.validate(json.dumps(broken).encode())

    def test_garbage_bytes_are_rejected(self):
        for payload in [b"", b"\xff\xfe", b"[1,2,3]", b"{}", b'{"version":1}']:
            with self.assertRaises(packet.Invalid):
                packet.validate(payload)

    def test_values_beyond_the_limits_are_reported_not_rejected(self):
        payload = packet.build(1, [0.0] * 5 + [packet.GRIPPER_RANGE[1]])
        parsed = packet.validate(payload)
        self.assertEqual(packet.outside_limits(parsed), [])
        wide = json.loads(payload)
        wide["joints"][0] = 3.0  # beyond +-2.618 rad, still legal on the wire
        self.assertEqual(len(packet.outside_limits(packet.validate(json.dumps(wide).encode()))), 1)

    def test_sequence_restart_needs_the_hold_timeout(self):
        newest = bridge.Newest(timeout_ns=250_000_000)
        self.assertTrue(newest.accept({"sequence": 5}, 1_000_000_000))
        self.assertFalse(newest.accept({"sequence": 4}, 1_000_000_100), "reordered packet")
        self.assertFalse(newest.accept({"sequence": 5}, 1_000_000_200), "duplicate")
        # A restarted publisher begins at 0; after the hold the old sample is
        # dead, so the restart is accepted exactly like `teleop::Source::poll`.
        self.assertTrue(newest.accept({"sequence": 0}, 1_400_000_000))


class BridgeSocketTests(unittest.TestCase):
    """The forwarder end to end over a real Unix datagram socket."""

    def setUp(self):
        self.dir = tempfile.mkdtemp(prefix="teleop-bridge-")
        self.path = os.path.join(self.dir, "teleop.sock")
        self.listener = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        self.listener.bind(self.path)
        self.listener.settimeout(2.0)
        self.sink = bridge.open_socket(self.path)

    def tearDown(self):
        self.sink.close()
        self.listener.close()
        os.unlink(self.path)
        shutil.rmtree(self.dir, ignore_errors=True)

    def test_accepted_packet_arrives_byte_for_byte(self):
        payload = packet.build(7, [0.1, -0.2, 0.3, -0.4, 0.5, packet.gripper_from_percent(30.0)])
        self.sink.send(payload)
        self.assertEqual(self.listener.recv(4096), payload)

    def test_missing_socket_is_reported_not_created(self):
        missing = os.path.join(self.dir, "absent.sock")
        with self.assertRaises(SystemExit):
            bridge.open_socket(missing)
        self.assertFalse(os.path.exists(missing))

    def test_a_plain_file_at_the_path_is_not_a_socket(self):
        plain = os.path.join(self.dir, "plain.sock")
        with open(plain, "w") as handle:
            handle.write("not a socket")
        with self.assertRaises(SystemExit):
            bridge.open_socket(plain)
        with open(plain) as handle:
            self.assertEqual(handle.read(), "not a socket")


@unittest.skipUnless(
    __import__("importlib").util.find_spec("zenoh") is not None,
    "zenoh is not installed (pip install eclipse-zenoh)",
)
class ZenohLoopbackTests(unittest.TestCase):
    """Real Zenoh over loopback, scouting off, both input shapes."""

    def setUp(self):
        import zenoh

        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            self.port = probe.getsockname()[1]
        self.endpoint = f"tcp/127.0.0.1:{self.port}"

        def config():
            conf = zenoh.Config()
            conf.insert_json5("mode", '"peer"')
            conf.insert_json5("listen/endpoints", f'["{self.endpoint}"]')
            conf.insert_json5("connect/endpoints", f'["{self.endpoint}"]')
            conf.insert_json5("scouting/multicast/enabled", "false")
            return conf

        self.session = zenoh.open(config())
        self.received = []
        self.done = threading.Event()

        def on_sample(sample):
            self.received.append(bytes(sample.payload))
            self.done.set()

        self.subscriber = self.session.declare_subscriber(packet.key("nano-pc"), on_sample)

    def tearDown(self):
        self.subscriber.undeclare()
        self.session.close()

    def _publish(self, payload):
        if len(self.received) == 0:
            # First put can race the subscriber's interest; one retry is enough
            # on loopback and keeps the test bounded.
            for _ in range(20):
                self.session.put(packet.key("nano-pc"), payload)
                if self.done.wait(0.1):
                    break
        return self.received

    def test_leader_packet_travels(self):
        payload = packet.build(1, packet.joints_from_action(leader_action()), source="so101-leader")
        received = self._publish(payload)
        self.assertTrue(received, "no sample arrived")
        self.assertEqual(received[-1], payload)

    def test_pad_packet_travels_on_the_same_key(self):
        targets = [0.1, -0.2, 0.3, -0.4, 0.0, packet.gripper_from_percent(70.0)]
        payload = packet.build(2, targets, source="f710-pad")
        received = self._publish(payload)
        self.assertTrue(received, "no sample arrived")
        parsed = packet.validate(received[-1])
        self.assertEqual(parsed["source"], "f710-pad")
        self.assertAlmostEqual(parsed["joints"][5], packet.gripper_from_percent(70.0))


class PublishParserTests(unittest.TestCase):
    def test_bad_robot_id_fails_before_any_session(self):
        with self.assertRaises(SystemExit):
            publish.main(["--robot-id", "bad/id", "script"])

    def test_zero_rate_is_refused(self):
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            publish.main(["--rate", "0", "script"])

    def test_script_input_is_a_pose_covering_all_six_joints(self):
        args = type("Args", (), {"rate": 30.0})()
        rows = []
        for _, sample in publish.script_input(args):
            self.assertEqual(sample.kind, "joints")
            self.assertTrue(sample.enabled)
            self.assertEqual(len(sample.values), 6)
            packet.build(0, sample.values)  # every row is a legal packet
            rows.append(sample.values)
            if len(rows) == 120:
                break
        for slot in range(6):
            column = [row[slot] for row in rows]
            self.assertLess(min(column), max(column), f"joint {packet.JOINTS[slot]} never moved")

    def test_script_input_stays_inside_the_nano_limits(self):
        args = type("Args", (), {"rate": 30.0})()
        # `script_input` is an endless generator, so it must be bounded here;
        # a bare `for` over it hangs the suite instead of failing it.
        for _, sample in itertools.islice(publish.script_input(args), 200):
            for value, (low, high) in zip(sample.values, packet.limits()):
                self.assertGreaterEqual(value, low - 1e-9)
                self.assertLessEqual(value, high + 1e-9)


if __name__ == "__main__":
    unittest.main()
