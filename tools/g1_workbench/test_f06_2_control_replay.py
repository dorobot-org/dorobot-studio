"""F-06.2 (pilot-1#20 / TC-F06-03) simulation process control, camera view & seek(t) replay tests."""

from __future__ import annotations

import copy
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import MagicMock

import numpy as np

THIS_DIR = Path(__file__).resolve().parent
if str(THIS_DIR) not in sys.path:
    sys.path.insert(0, str(THIS_DIR))

from business_workspaces import guard_command
from nexus_model import home_position, model_contract
from observation import LiveModuleView, RecordedPlayback
from physics_contract import physics_contract
from rendering import OrbitView

from runtime import Runtime


def _make_floating_trajectory(num_frames: int = 21, dt: float = 0.1) -> list[dict]:
    contract, digest = model_contract("floating")
    names = list(contract["controller"])
    base_q = [home_position(n) for n in names]
    frames: list[dict] = []
    for idx in range(num_frames):
        stamp = round(idx * dt, 4)
        pose = np.eye(4, dtype=float)
        pose[0, 3] = round(0.15 * idx, 4)
        pose[1, 3] = round(0.05 * np.sin(0.3 * idx), 4)
        pose[2, 3] = 0.75
        q = [round(v + 0.01 * idx, 6) for v in base_q]
        frames.append(
            {
                "model_sha256": digest,
                "base_mode": "floating",
                "sim_time": stamp,
                "sequence": idx * 10,
                "physics_contract": physics_contract("floating"),
                "joint_names": names,
                "joint_positions": q,
                "world_from_links": {"pelvis": pose.tolist()},
                "world_from_optical": {
                    cam: np.eye(4, dtype=float).tolist()
                    for cam in ("head", "left_wrist", "right_wrist")
                },
            }
        )
    return frames


class F062ControlAndReplayTest(unittest.TestCase):
    def _make_playback(self, num_frames: int = 21) -> RecordedPlayback:
        renderer = MagicMock()
        renderer.info.return_value = {"backend": "mock-test"}
        pb = RecordedPlayback(
            _make_floating_trajectory(num_frames=num_frames),
            {},
            job_id="f06-2-test",
            episode=0,
            renderer_factory=lambda _: renderer,
        )
        self.addCleanup(pb.close)
        return pb

    def _make_runtime(self, *, observer=None, live=None, replay=None, workspace="manipulation") -> Runtime:
        r = Runtime.__new__(Runtime)
        r.workspace = workspace
        r.sim = SimpleNamespace(camera=OrbitView(), reset=MagicMock(), hold=MagicMock())
        r.observer = observer
        r.observer_tick = 0.0
        r.policy = None
        r.agent = None
        r.replay = replay
        r.modules = SimpleNamespace(active=None, future=None, view=live)
        r.store = SimpleNamespace(active=None)
        r.lease = None
        r.running = False
        r.error = None
        r.sequences = {}
        r.native_motion = None
        r.native_result = None
        r.overview_owner = None
        r.overview_revision = 0
        r.collection = False
        r.collection_stopping = False
        return r

    def test_start_pause_resume_and_reset_state_transitions(self) -> None:
        pb = self._make_playback(num_frames=11)
        r = self._make_runtime(observer=pb)

        res_run = r.command("run", {})
        self.assertTrue(r.running)
        self.assertIn("Observation playing", res_run["message"])

        res_pause = r.command("pause", {})
        self.assertFalse(r.running)
        self.assertEqual(res_pause["message"], "Paused")

        # Advance to end, then run again wraps to index 0 cleanly.
        pb.seek_index(10)
        self.assertEqual(pb.index, 10)
        r.command("run", {})
        self.assertTrue(r.running)
        self.assertEqual(pb.index, 0)

        # Home restores reset state and halts running flag.
        res_home = r.command("home", {})
        self.assertFalse(r.running)
        self.assertEqual(res_home["message"], "Home restored")
        r.sim.reset.assert_called_once()

    def test_view_camera_controls_and_atomic_invalid_rejection(self) -> None:
        pb = self._make_playback(num_frames=5)
        r = self._make_runtime(observer=pb)
        before = r.overview_state()

        updated = r.command(
            "view",
            {
                "azimuth": 120.0,
                "elevation": -22.5,
                "distance": 4.2,
                "lookat": [0.5, -0.2, 0.9],
                "appearance": "night",
                "show_grid": True,
                "viewport_size": [1280, 720],
            },
        )["overview_view"]
        self.assertEqual(updated["azimuth"], 120.0)
        self.assertEqual(updated["elevation"], -22.5)
        self.assertEqual(updated["distance"], 4.2)
        np.testing.assert_allclose(updated["lookat"], [0.5, -0.2, 0.9])
        self.assertEqual(updated["appearance"], "night")
        self.assertTrue(updated["show_grid"])
        self.assertGreater(updated["revision"], before["revision"])

        # Atomic rejection: invalid appearance or NaN distance leaves state untouched.
        snapshot = r.overview_state()
        for bad in (
            {"appearance": "sunset"},
            {"distance": float("nan")},
            {"elevation": 99.0},
            {"show_grid": "yes"},
        ):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                r.command("view", bad)
            self.assertEqual(r.overview_state(), snapshot)

    def test_seek_time_and_index_exact_consistency_and_clamping(self) -> None:
        pb = self._make_playback(num_frames=21)  # sim_time: 0.0, 0.1, ..., 2.0
        r = self._make_runtime(observer=pb)

        # Forward seek to t=1.25 -> index 12 (t=1.2)
        res1 = r.command("replay/seek", {"time": 1.25})
        self.assertEqual(res1["replay"]["index"], 12)
        state_at_12 = copy.deepcopy(pb.state())
        snap_at_12 = pb.render_snapshot()

        # Backward seek to t=0.35 -> index 3 (t=0.3)
        res2 = r.command("replay/seek", {"time": 0.35})
        self.assertEqual(res2["replay"]["index"], 3)
        self.assertNotEqual(pb.state()["joint_positions"], state_at_12["joint_positions"])

        # Repeat seek back to t=1.25 -> bit-identical state & pelvis pose
        res3 = r.command("replay/seek", {"time": 1.25})
        self.assertEqual(res3["replay"]["index"], 12)
        self.assertEqual(pb.state()["joint_positions"], state_at_12["joint_positions"])
        self.assertEqual(pb.state()["world_from_links"], state_at_12["world_from_links"])
        self.assertEqual(pb.render_snapshot().sequence, snap_at_12.sequence)

        # Boundary clamping: negative time -> 0, beyond end -> last frame (20)
        self.assertEqual(r.command("replay/seek", {"time": -10.0})["replay"]["index"], 0)
        self.assertEqual(r.command("replay/seek", {"time": 999.0})["replay"]["index"], 20)

        # Seek by index
        self.assertEqual(r.command("replay/seek", {"index": 7})["replay"]["index"], 7)
        self.assertAlmostEqual(pb.play_time, 0.7, places=5)

    def test_step_and_speed_control_and_validation(self) -> None:
        pb = self._make_playback(num_frames=11)  # 0.0 .. 1.0
        r = self._make_runtime(observer=pb)
        r.running = True

        # Single step pauses playback and advances deterministically
        s1 = r.command("replay/step", {"delta": 3})
        self.assertFalse(r.running)
        self.assertEqual(s1["replay"]["index"], 3)

        s2 = r.command("replay/step", {"delta": -2})
        self.assertEqual(s2["replay"]["index"], 1)

        # Speed control scales advance(dt)
        sp = r.command("replay/speed", {"speed": 2.0})
        self.assertEqual(sp["replay"]["playback_speed"], 2.0)
        pb.seek(0.0)
        pb.advance(0.25)  # 0.25 * 2.0 = 0.5s -> index 5
        self.assertEqual(pb.index, 5)

        # Validation rejects NaN, bool, out-of-range speed, and ambiguous seek args
        for op, payload in (
            ("replay/seek", {}),
            ("replay/seek", {"time": 0.5, "index": 5}),
            ("replay/seek", {"time": float("nan")}),
            ("replay/seek", {"index": True}),
            ("replay/step", {"delta": True}),
            ("replay/speed", {"speed": 0.01}),
            ("replay/speed", {"speed": 20.0}),
        ):
            with self.subTest(op=op, payload=payload), self.assertRaises(ValueError):
                r.command(op, payload)

    def test_fixed_base_control_replay_seek_and_workspace_guards(self) -> None:
        frames = [{"sim_time": i * 0.2, "action": [0.0] * 12} for i in range(10)]
        r = self._make_runtime(replay={"frames": frames, "index": 0}, workspace="manipulation")

        self.assertEqual(r.command("replay/seek", {"time": 0.65})["replay"]["index"], 3)
        self.assertEqual(r.command("replay/step", {"delta": 2})["replay"]["index"], 5)
        self.assertEqual(r.command("replay/step", {"delta": -10})["replay"]["index"], 0)

        # RL workspace permits replay/seek, replay/step, replay/speed; showcase rejects them.
        for op in ("replay/seek", "replay/step", "replay/speed"):
            self.assertEqual(guard_command("rl", op, {"time": 0.0}), {"time": 0.0})
            with self.assertRaises(ValueError):
                guard_command("showcase", op, {"time": 0.0})

    def test_live_module_follow_camera_integrates_with_view_command(self) -> None:
        frames = _make_floating_trajectory(num_frames=3)
        renderer = MagicMock()
        renderer.info.return_value = {"backend": "mock-test"}
        live = LiveModuleView(frames[0], {}, renderer_factory=lambda _: renderer)
        self.addCleanup(live.close)
        r = self._make_runtime(live=live)

        live.update(frames[2])
        view = r.command("view", {"follow_robot": True, "follow_offset": [0.2, -0.1, 0.85]})["overview_view"]
        np.testing.assert_allclose(view["lookat"], [0.3 + 0.2, frames[2]["world_from_links"]["pelvis"][1][3] - 0.1, 0.85])


if __name__ == "__main__":
    unittest.main()
