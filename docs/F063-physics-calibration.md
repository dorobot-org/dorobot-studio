# F-06.3 — Chassis & Robotic Arm Physics Parameter Calibration (`pilot-1#162`)

Implements `TC-F06-02` physical parameter configuration, versioned persistence,
and real-vs-sim residual calibration for both **mobile robot chassis** and
**robotic arms** inside DoRobot Studio (`tools/g1_workbench`).

## Scope & Architecture

- **Versioned Profiles (`dorobot.physics-calibration-profile.v1`)**
  - Built-in nominal profiles:
    - `data/robot_profiles/physics_calibration/dora_max_nominal.json` (DORA MAX wheeled chassis + 6-DoF manipulator + gripper)
    - `data/robot_profiles/physics_calibration/g1_23dof_nominal.json` (Unitree G1 23-DoF locomotion base + 10-DoF dual arms + Dex1 grippers matching `G1_23_ACTION_NAMES`)
  - Every profile enforces strict finite bounds validation (`mass_kg`, `inertia_kgm2`, `friction_mu`, `contact_stiffness_n_m`, `kp`, `kd`, `damping`, `armature`, `effort_limit_nm`, `lower_rad < upper_rad`), tracks `profile_version`, `parameter_source`, `parent_sha256`, and verifies canonical `content_sha256` on load.
  - Arm parameters export directly to Studio's Nexus controller recipe keys (`kp`, `kd`, `effort`, `armature`, `damping`, `lower`, `upper`) via `PhysicsCalibrationProfile.to_nexus_controller_overrides()`.
- **Bounded Residual Calibration (`physics_calibration.py`)**
  - Pure-NumPy bounded Levenberg-Marquardt solver (zero extra runtime dependencies beyond NumPy).
  - **Mobile Chassis**: fits `mass_kg`, `friction_mu`, `viscous_drag_n_s_m`, `inertia_kgm2[2]`, and `yaw_damping_nm_s_rad` against longitudinal (`vx`) and yaw (`wz`) velocity traces.
  - **Robotic Arm**: fits per-joint `kp`, `kd`, `damping`, `friction_mu`, and `armature` against commanded vs. measured joint trajectories (`q`, optional `dq`).
  - Generates an auditable bundle (`*_calibrated_profile.json`, `*_calibration_report.json`, `*_calibration_report.md`) with before/after RMSE, max error, percentage reduction, and parameter diffs.

## Quick Verification Commands

```bash
# Run unit tests (auto-discovered by .github/workflows/robotics-python.yml)
python -m unittest tools/g1_workbench/test_physics_calibration.py -v

# Run end-to-end demo calibration & export report bundle
python tools/g1_workbench/physics_calibration.py --robot dora_max --demo-calibration --output-dir tmp/f06_3_dora_max
python tools/g1_workbench/physics_calibration.py --robot g1_23dof --demo-calibration --output-dir tmp/f06_3_g1
```

## What Is NOT Proven

- Passing unit tests and `--demo-calibration` produces `SIM_CALIBRATED` evidence using synthetic perturbed reference trajectories.
- It does **not** prove physical hardware identification (`HARDWARE_IDENTIFIED`) or contact safety on real floors/workpieces; Phase 3 real-robot logged traces (`cmd_vx/wz`, `odom`, `joint_states`) are still required before physical field sign-off.
