"""Unit & real Nexus physics integration tests for F-06.1 custom 3D URDF robot simulation."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools" / "g1_workbench"))

from custom_robot_sim import (  # noqa: E402
    SCHEMA_REPORT,
    SCHEMA_TRACE,
    _build_dorobot_profile,
    _simulate_2d_lidar,
    _wxyz_to_xyzw,
    inspect_imported_urdf,
    run_custom_robot_simulation,
)
from native_simulation import current as native_sim_current  # noqa: E402


class CustomRobotSimTest(unittest.TestCase):
    def test_inspect_classifies_so101_arm_and_adora_nano_mobile_chassis(self) -> None:
        so101 = inspect_imported_urdf(ROOT / "data" / "so101" / "so101_new_calib.urdf", category="fixed_arm")
        self.assertEqual(so101["sim_class"], "robotic_arm")
        self.assertEqual(len(so101["joints"]), 6)
        self.assertEqual(so101["ee_link"], "gripper_frame_link")
        self.assertGreaterEqual(so101["mesh_count"], 12)

        nano = inspect_imported_urdf(ROOT / "data" / "adora_nano" / "adora_nano.urdf", category="auto")
        self.assertEqual(nano["sim_class"], "mobile_chassis")
        self.assertEqual(len(nano["wheel_joints"]), 3)
        self.assertGreaterEqual(len(nano["arm_joints"]), 12)
        self.assertGreaterEqual(nano["mesh_count"], 30)

        so100 = inspect_imported_urdf(ROOT / "data" / "so100" / "so100.urdf", category="auto")
        self.assertEqual(so100["sim_class"], "robotic_arm")
        self.assertEqual(len(so100["joints"]), 6)

    def test_auto_classifies_humanoid_and_quadruped_urdfs(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pkg = Path(td)
            quad = pkg / "quad.urdf"
            quad_joints = "\n".join(
                f'<link name="{leg}_{part}"/>'
                f'<joint name="{leg}_{part}_joint" type="revolute">'
                f'<parent link="torso"/><child link="{leg}_{part}"/>'
                f'<limit lower="-1.5" upper="1.5" effort="40" velocity="5"/></joint>'
                for leg in ("FL", "FR", "HL", "HR")
                for part in ("HipX", "HipY", "Knee")
            )
            quad.write_text(f'<robot name="qdog"><link name="torso"/>{quad_joints}</robot>', encoding="utf-8")
            q_meta = inspect_imported_urdf(quad, package_root=pkg, category="auto")
            self.assertEqual(q_meta["sim_class"], "quadruped")

            hum = pkg / "hum.urdf"
            hum_joints = "\n".join(
                f'<link name="{jn}_link"/>'
                f'<joint name="{jn}" type="revolute">'
                f'<parent link="pelvis"/><child link="{jn}_link"/>'
                f'<limit lower="-1.5" upper="1.5" effort="60" velocity="5"/></joint>'
                for jn in (
                    "left_hip_pitch_joint",
                    "left_knee_joint",
                    "right_hip_pitch_joint",
                    "right_knee_joint",
                    "left_shoulder_pitch_joint",
                    "left_elbow_joint",
                )
            )
            hum.write_text(f'<robot name="hbot"><link name="pelvis"/>{hum_joints}</robot>', encoding="utf-8")
            h_meta = inspect_imported_urdf(hum, package_root=pkg, category="auto")
            self.assertEqual(h_meta["sim_class"], "humanoid")

    def test_rejects_mesh_path_escape_outside_package_root(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pkg = Path(td) / "robot_pkg"
            pkg.mkdir()
            bad_urdf = pkg / "escape.urdf"
            bad_urdf.write_text(
                '<robot name="bad"><link name="base"><visual><geometry>'
                '<mesh filename="../outside.stl"/></geometry></visual></link>'
                '<link name="tip"/><joint name="j0" type="revolute">'
                '<parent link="base"/><child link="tip"/>'
                '<limit lower="-1" upper="1" effort="10" velocity="1"/></joint></robot>',
                encoding="utf-8",
            )
            with self.assertRaises(ValueError):
                inspect_imported_urdf(bad_urdf, package_root=pkg)

    def test_quaternion_conversion_lidar_and_profiles_cpu(self) -> None:
        self.assertEqual(_wxyz_to_xyzw([1.0, 0.0, 0.0, 0.0]), [0.0, 0.0, 0.0, 1.0])
        self.assertEqual(_wxyz_to_xyzw([0.9, 0.1, 0.2, 0.3]), [0.1, 0.2, 0.3, 0.9])
        scan = _simulate_2d_lidar([0.0, 0.0, 0.1], yaw=0.0, num_beams=36, room_half=3.0)
        self.assertEqual(scan["num_beams"], 36)
        self.assertAlmostEqual(scan["min_range_m"], 3.0, places=2)
        so101 = inspect_imported_urdf(ROOT / "data" / "so101" / "so101_new_calib.urdf", category="fixed_arm")
        prof = _build_dorobot_profile(so101)
        self.assertEqual(prof["profile_status"], "sim_verified_hardware_unverified")
        self.assertEqual(prof["action_dim"], 6)

    @unittest.skipUnless(native_sim_current(), "Requires compiled native Nexus simulation runtime binary")
    def test_real_nexus_closed_loop_both_arm_and_mobile_chassis(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            out = Path(td)
            # 1. Robotic Arm (SO-101)
            arm_rep = run_custom_robot_simulation(
                ROOT / "data" / "so101" / "so101_new_calib.urdf",
                out / "so101",
                category="fixed_arm",
                duration_s=0.8,
            )
            self.assertEqual(arm_rep["schema"], SCHEMA_REPORT)
            self.assertTrue(arm_rep["passed"], arm_rep)
            self.assertEqual(arm_rep["sim_class"], "robotic_arm")
            self.assertGreater(arm_rep["metrics"]["max_joint_excursion_rad"], 0.2)
            self.assertGreater(arm_rep["metrics"]["ee_max_displacement_m"], 0.05)
            self.assertTrue(Path(arm_rep["artifacts"]["robot_profile"]).is_file())
            arm_trace = json.loads(Path(arm_rep["artifacts"]["viewport_trace"]).read_text(encoding="utf-8"))
            self.assertEqual(arm_trace["schema"], SCHEMA_TRACE)
            self.assertGreaterEqual(len(arm_trace["frames"]), 15)
            # Verify xyzw scalar w is element [3] (~1.0 for upright fixed base)
            self.assertGreater(abs(arm_trace["frames"][0]["base_quat_xyzw"][3]), 0.99)

            # 2. Mobile Chassis + Dual Arms (Adora Nano)
            mob_rep = run_custom_robot_simulation(
                ROOT / "data" / "adora_nano" / "adora_nano.urdf",
                out / "adora_nano",
                category="mobile_manipulator",
                duration_s=0.8,
            )
            self.assertEqual(mob_rep["schema"], SCHEMA_REPORT)
            self.assertTrue(mob_rep["passed"], mob_rep)
            self.assertEqual(mob_rep["sim_class"], "mobile_chassis")
            self.assertGreater(mob_rep["metrics"]["base_xy_path_length_m"], 0.01)
            self.assertTrue(mob_rep["sensors_verified"]["lidar_2d"]["enabled"])
            self.assertEqual(mob_rep["sensors_verified"]["lidar_2d"]["last"]["num_beams"], 36)
            self.assertGreaterEqual(len(mob_rep["sensors_verified"]["camera_links"]), 3)
            mob_trace = json.loads(Path(mob_rep["artifacts"]["viewport_trace"]).read_text(encoding="utf-8"))
            for f in mob_trace["frames"]:
                qx, qy, _qz, qw = f["base_quat_xyzw"]
                self.assertGreater(abs(qw), 0.85, f"Chassis scalar w invalid (not xyzw?): {f['base_quat_xyzw']}")
                self.assertLess(abs(qx), 0.15, f"Chassis excessive roll: {f['base_quat_xyzw']}")
                self.assertLess(abs(qy), 0.15, f"Chassis excessive pitch: {f['base_quat_xyzw']}")


if __name__ == "__main__":
    unittest.main()
