"""Unit tests for F-06.3 (pilot-1#162 / TC-F06-02) chassis and arm physics calibration."""

from __future__ import annotations

import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

import numpy as np

THIS_DIR = Path(__file__).resolve().parent
if str(THIS_DIR) not in sys.path:
    sys.path.insert(0, str(THIS_DIR))

from physics_calibration import (
    DEFAULT_PROFILES_DIR,
    ArmJointPhysicsParams,
    ArmJointTrace,
    ChassisPhysicsParams,
    ChassisTrace,
    PhysicsCalibrationProfile,
    build_demo_reference_traces,
    calibrate_arm_joint,
    calibrate_chassis,
    calibrate_profile,
    simulate_arm_joint,
    simulate_chassis,
)
from physics_calibration import main as cli_main


class PhysicsCalibrationTest(unittest.TestCase):
    def test_builtin_nominal_profiles_load_and_verify_sha256(self) -> None:
        for name in ("dora_max_nominal.json", "g1_23dof_nominal.json"):
            path = DEFAULT_PROFILES_DIR / name
            self.assertTrue(path.is_file(), f"Missing built-in profile {path}")
            profile = PhysicsCalibrationProfile.load_json(path, verify_sha256=True)
            self.assertEqual(profile.content_sha256, profile.compute_sha256())
            self.assertIsNotNone(profile.chassis)
            self.assertGreaterEqual(len(profile.arm_joints), 7)

        g1 = PhysicsCalibrationProfile.load_json(DEFAULT_PROFILES_DIR / "g1_23dof_nominal.json")
        self.assertEqual(len(g1.arm_joints), 12)
        overrides = g1.to_nexus_controller_overrides()
        self.assertIn("left_shoulder_pitch_joint", overrides)
        self.assertEqual(
            set(overrides["left_shoulder_pitch_joint"].keys()),
            {"name", "kp", "kd", "effort", "armature", "damping", "lower", "upper"},
        )

    def test_validation_rejects_invalid_physics_and_tampered_sha256(self) -> None:
        with self.assertRaises(ValueError):
            ChassisPhysicsParams(mass_kg=-5.0).validate()
        with self.assertRaises(ValueError):
            ChassisPhysicsParams(friction_mu=float("nan")).validate()
        with self.assertRaises(ValueError):
            ArmJointPhysicsParams(
                name="bad_joint",
                mass_kg=1.0,
                inertia_kgm2=0.05,
                kp=50.0,
                kd=2.0,
                damping=0.2,
                armature=0.01,
                friction_mu=0.1,
                contact_stiffness_n_m=5000.0,
                effort_limit_nm=20.0,
                lower_rad=1.0,
                upper_rad=0.5,
            ).validate()

        raw = json.loads((DEFAULT_PROFILES_DIR / "dora_max_nominal.json").read_text(encoding="utf-8"))
        raw["chassis"]["mass_kg"] = 99.0
        with self.assertRaises(ValueError):
            PhysicsCalibrationProfile.from_dict(raw, verify_sha256=True)

    def test_save_and_reload_roundtrip_preserves_sha256_and_lineage(self) -> None:
        nominal = PhysicsCalibrationProfile.load_json(DEFAULT_PROFILES_DIR / "dora_max_nominal.json")
        chassis_trace, arm_traces = build_demo_reference_traces(nominal, steps=140)
        calibrated, report = calibrate_profile(
            nominal,
            chassis_trace=chassis_trace,
            arm_traces=arm_traces[:1],
            new_version="1.1.0-test",
            source_uri="unittest://roundtrip",
        )
        self.assertTrue(report.passed)
        self.assertEqual(calibrated.parent_sha256, nominal.compute_sha256())
        self.assertNotEqual(calibrated.content_sha256, nominal.content_sha256)

        with tempfile.TemporaryDirectory() as tmp:
            bundle = report.save_bundle(tmp, calibrated)
            reloaded = PhysicsCalibrationProfile.load_json(bundle["profile_json"], verify_sha256=True)
            self.assertEqual(reloaded.content_sha256, calibrated.content_sha256)
            self.assertEqual(reloaded.parent_sha256, nominal.content_sha256)
            report_json = json.loads(bundle["report_json"].read_text(encoding="utf-8"))
            self.assertTrue(report_json["passed"])
            self.assertEqual(report_json["evidence_class"], "SIM_CALIBRATED")
            report_md = bundle["report_md"].read_text(encoding="utf-8")
            self.assertIn("Before vs. After Trajectory Error Comparison", report_md)
            self.assertIn("What Is Not Proven", report_md)

    def test_chassis_calibration_reduces_velocity_and_yaw_rmse_over_80_percent(self) -> None:
        nominal = ChassisPhysicsParams(
            mass_kg=45.0,
            inertia_kgm2=[1.8, 2.2, 2.8],
            friction_mu=0.06,
            viscous_drag_n_s_m=5.0,
            yaw_damping_nm_s_rad=2.0,
        )
        truth = ChassisPhysicsParams(
            mass_kg=64.0,
            inertia_kgm2=[1.8, 2.2, 4.1],
            friction_mu=0.22,
            viscous_drag_n_s_m=14.0,
            yaw_damping_nm_s_rad=5.5,
        )
        dt = 0.01
        t = np.arange(220, dtype=np.float64) * dt
        cmd_vx = np.where(t < 0.7, 0.9, np.where(t < 1.4, -0.5, 0.7 * np.sin(2.5 * t)))
        cmd_wz = np.where(t < 0.8, 0.65, np.where(t < 1.5, -0.6, 0.55 * np.cos(2.1 * t)))
        sim_truth = simulate_chassis(truth, cmd_vx, cmd_wz, dt)
        trace = ChassisTrace(
            dt_s=dt,
            cmd_vx=cmd_vx,
            cmd_wz=cmd_wz,
            meas_vx=sim_truth["vx"],
            meas_wz=sim_truth["wz"],
        )

        calibrated, diffs, metrics, iters = calibrate_chassis(nominal, trace)
        self.assertGreaterEqual(iters, 1)
        self.assertEqual(len(diffs), 5)
        self.assertEqual(len(metrics), 2)
        for m in metrics:
            self.assertTrue(m.passed, f"{m.channel} failed: {m}")
            self.assertLess(m.after_rmse, m.before_rmse * 0.2)
            self.assertGreater(m.rmse_reduction_pct, 80.0)
        self.assertAlmostEqual(calibrated.mass_kg, truth.mass_kg, delta=3.5)
        self.assertAlmostEqual(calibrated.friction_mu, truth.friction_mu, delta=0.03)

    def test_arm_joint_calibration_reduces_tracking_rmse_over_80_percent(self) -> None:
        g1 = PhysicsCalibrationProfile.load_json(DEFAULT_PROFILES_DIR / "g1_23dof_nominal.json")
        nominal_joint = g1.arm_joint_map()["left_shoulder_pitch_joint"]
        truth_joint = ArmJointPhysicsParams.from_dict(
            {
                **nominal_joint.to_dict(),
                "kp": 64.0,
                "kd": 9.5,
                "damping": 1.6,
                "friction_mu": 0.95,
                "armature": 0.055,
            }
        )
        dt = 0.01
        t = np.arange(220, dtype=np.float64) * dt
        q_cmd = 0.35 * np.sin(2.5 * t) + 0.2 * np.sign(np.sin(1.1 * t))
        sim_truth = simulate_arm_joint(truth_joint, q_cmd, dt, initial_q=float(q_cmd[0]))
        trace = ArmJointTrace(
            joint_name=nominal_joint.name,
            dt_s=dt,
            q_cmd=q_cmd,
            q_meas=sim_truth["q"],
            dq_meas=sim_truth["dq"],
            initial_q=float(q_cmd[0]),
        )

        calibrated, diffs, metric, iters = calibrate_arm_joint(nominal_joint, trace)
        self.assertGreaterEqual(iters, 1)
        self.assertEqual(len(diffs), 5)
        self.assertTrue(metric.passed, f"arm calibration failed: {metric}")
        self.assertGreater(metric.rmse_reduction_pct, 80.0)
        self.assertLess(metric.after_rmse, 0.005)
        nexus_entry = calibrated.to_nexus_controller_entry()
        self.assertEqual(nexus_entry["name"], "left_shoulder_pitch_joint")
        self.assertAlmostEqual(nexus_entry["kp"], calibrated.kp)

    def test_cli_demo_calibration_for_dora_max_and_g1(self) -> None:
        for robot in ("dora_max", "g1_23dof"):
            with tempfile.TemporaryDirectory() as tmp:
                buf = io.StringIO()
                with redirect_stdout(buf):
                    rc = cli_main(["--robot", robot, "--demo-calibration", "--output-dir", tmp])
                self.assertEqual(rc, 0, f"CLI failed for {robot}: {buf.getvalue()}")
                payload = json.loads(buf.getvalue())
                self.assertTrue(payload["passed"])
                self.assertEqual(payload["robot_type"], robot)
                self.assertTrue((Path(tmp) / f"{robot}_calibrated_profile.json").is_file())
                self.assertTrue((Path(tmp) / f"{robot}_calibration_report.md").is_file())


if __name__ == "__main__":
    unittest.main()
