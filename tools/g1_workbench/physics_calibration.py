"""F-06.3 (pilot-1#162 / TC-F06-02) chassis and robotic arm physics parameter calibration.

Provides:
- Versioned, SHA-256-verified physics parameter profiles covering both mobile
  chassis dynamics (mass, inertia, friction, contact stiffness, drag/damping)
  and per-joint robotic arm actuator parameters aligned with Studio's Nexus
  controller recipe (`kp`, `kd`, `effort`, `armature`, `damping`, `lower`, `upper`).
- Pure-NumPy bounded Levenberg-Marquardt residual calibration fitting simulation
  parameters to measured trajectories for mobile chassis and robotic arms.
- Reproducible before/after RMSE & max-error comparison reports in JSON and
  Markdown with explicit provenance and honest evidence classification.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
from copy import deepcopy
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import numpy as np

SCHEMA_VERSION = "dorobot.physics-calibration-profile.v1"
REPORT_SCHEMA_VERSION = "dorobot.physics-calibration-report.v1"
ALLOWED_PARAMETER_SOURCES = (
    "urdf_nominal",
    "cad_estimate",
    "sim_calibrated",
    "hardware_identified",
)
ALLOWED_EVIDENCE_CLASSES = (
    "NOMINAL_PLACEHOLDER",
    "SIM_CALIBRATED",
    "HARDWARE_IDENTIFIED",
)
GRAVITY_M_S2 = 9.81
ROOT = Path(__file__).resolve().parents[2]
DEFAULT_PROFILES_DIR = ROOT / "data" / "robot_profiles" / "physics_calibration"


def _require_finite(value: Any, name: str, *, min_val: float | None = None, max_val: float | None = None) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise TypeError(f"{name} must be a finite number, got {value!r}")
    out = float(value)
    if not math.isfinite(out):
        raise ValueError(f"{name} must be finite, got {value!r}")
    if min_val is not None and out < min_val:
        raise ValueError(f"{name} must be >= {min_val}, got {out}")
    if max_val is not None and out > max_val:
        raise ValueError(f"{name} must be <= {max_val}, got {out}")
    return out


def _canonical_sha256(payload: dict[str, Any]) -> str:
    clean = {k: v for k, v in payload.items() if k != "content_sha256"}
    raw = json.dumps(clean, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    return hashlib.sha256(raw).hexdigest()


@dataclass
class ChassisPhysicsParams:
    """Physical & contact parameters for a mobile robot chassis."""

    chassis_type: str = "diff_drive"
    mass_kg: float = 45.0
    inertia_kgm2: list[float] = field(default_factory=lambda: [1.8, 2.2, 3.0])
    friction_mu: float = 0.08
    contact_stiffness_n_m: float = 12000.0
    viscous_drag_n_s_m: float = 6.0
    yaw_damping_nm_s_rad: float = 2.5
    wheel_radius_m: float = 0.10
    track_width_m: float = 0.48
    drive_gain_n_per_mps: float = 260.0
    yaw_gain_nm_per_radps: float = 85.0
    max_drive_force_n: float = 320.0
    max_yaw_torque_nm: float = 120.0
    max_linear_vel_m_s: float = 1.5
    max_angular_vel_rad_s: float = 1.5

    def validate(self) -> None:
        if not isinstance(self.chassis_type, str) or not self.chassis_type.strip():
            raise ValueError("chassis_type must be a non-empty string")
        _require_finite(self.mass_kg, "chassis.mass_kg", min_val=0.5, max_val=2000.0)
        if not isinstance(self.inertia_kgm2, (list, tuple)) or len(self.inertia_kgm2) != 3:
            raise ValueError("chassis.inertia_kgm2 must be a 3-element [ixx, iyy, izz] list")
        for idx, val in enumerate(self.inertia_kgm2):
            _require_finite(val, f"chassis.inertia_kgm2[{idx}]", min_val=1e-4, max_val=5000.0)
        _require_finite(self.friction_mu, "chassis.friction_mu", min_val=0.0, max_val=2.5)
        _require_finite(self.contact_stiffness_n_m, "chassis.contact_stiffness_n_m", min_val=10.0, max_val=1e7)
        _require_finite(self.viscous_drag_n_s_m, "chassis.viscous_drag_n_s_m", min_val=0.0, max_val=2000.0)
        _require_finite(self.yaw_damping_nm_s_rad, "chassis.yaw_damping_nm_s_rad", min_val=0.0, max_val=2000.0)
        _require_finite(self.wheel_radius_m, "chassis.wheel_radius_m", min_val=0.01, max_val=1.0)
        _require_finite(self.track_width_m, "chassis.track_width_m", min_val=0.05, max_val=3.0)
        _require_finite(self.drive_gain_n_per_mps, "chassis.drive_gain_n_per_mps", min_val=1.0, max_val=1e5)
        _require_finite(self.yaw_gain_nm_per_radps, "chassis.yaw_gain_nm_per_radps", min_val=1.0, max_val=1e5)
        _require_finite(self.max_drive_force_n, "chassis.max_drive_force_n", min_val=1.0, max_val=1e5)
        _require_finite(self.max_yaw_torque_nm, "chassis.max_yaw_torque_nm", min_val=1.0, max_val=1e5)
        _require_finite(self.max_linear_vel_m_s, "chassis.max_linear_vel_m_s", min_val=0.05, max_val=15.0)
        _require_finite(self.max_angular_vel_rad_s, "chassis.max_angular_vel_rad_s", min_val=0.05, max_val=15.0)

    def to_dict(self) -> dict[str, Any]:
        return {
            "chassis_type": self.chassis_type,
            "mass_kg": float(self.mass_kg),
            "inertia_kgm2": [float(v) for v in self.inertia_kgm2],
            "friction_mu": float(self.friction_mu),
            "contact_stiffness_n_m": float(self.contact_stiffness_n_m),
            "viscous_drag_n_s_m": float(self.viscous_drag_n_s_m),
            "yaw_damping_nm_s_rad": float(self.yaw_damping_nm_s_rad),
            "wheel_radius_m": float(self.wheel_radius_m),
            "track_width_m": float(self.track_width_m),
            "drive_gain_n_per_mps": float(self.drive_gain_n_per_mps),
            "yaw_gain_nm_per_radps": float(self.yaw_gain_nm_per_radps),
            "max_drive_force_n": float(self.max_drive_force_n),
            "max_yaw_torque_nm": float(self.max_yaw_torque_nm),
            "max_linear_vel_m_s": float(self.max_linear_vel_m_s),
            "max_angular_vel_rad_s": float(self.max_angular_vel_rad_s),
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> ChassisPhysicsParams:
        obj = cls(
            chassis_type=str(data.get("chassis_type", "diff_drive")),
            mass_kg=float(data["mass_kg"]),
            inertia_kgm2=[float(v) for v in data["inertia_kgm2"]],
            friction_mu=float(data["friction_mu"]),
            contact_stiffness_n_m=float(data["contact_stiffness_n_m"]),
            viscous_drag_n_s_m=float(data["viscous_drag_n_s_m"]),
            yaw_damping_nm_s_rad=float(data["yaw_damping_nm_s_rad"]),
            wheel_radius_m=float(data["wheel_radius_m"]),
            track_width_m=float(data["track_width_m"]),
            drive_gain_n_per_mps=float(data.get("drive_gain_n_per_mps", 260.0)),
            yaw_gain_nm_per_radps=float(data.get("yaw_gain_nm_per_radps", 85.0)),
            max_drive_force_n=float(data.get("max_drive_force_n", 320.0)),
            max_yaw_torque_nm=float(data.get("max_yaw_torque_nm", 120.0)),
            max_linear_vel_m_s=float(data.get("max_linear_vel_m_s", 1.5)),
            max_angular_vel_rad_s=float(data.get("max_angular_vel_rad_s", 1.5)),
        )
        obj.validate()
        return obj


@dataclass
class ArmJointPhysicsParams:
    """Per-joint actuator, inertial, friction, and limit parameters aligned with Nexus."""

    name: str
    mass_kg: float
    inertia_kgm2: float
    kp: float
    kd: float
    damping: float
    armature: float
    friction_mu: float
    contact_stiffness_n_m: float
    effort_limit_nm: float
    lower_rad: float
    upper_rad: float
    gravity_torque_nm: float = 0.0
    slew_rate_rad_s: float = 3.0

    def validate(self) -> None:
        if not isinstance(self.name, str) or not self.name.strip():
            raise ValueError("joint.name must be a non-empty string")
        _require_finite(self.mass_kg, f"{self.name}.mass_kg", min_val=0.01, max_val=200.0)
        _require_finite(self.inertia_kgm2, f"{self.name}.inertia_kgm2", min_val=1e-5, max_val=50.0)
        _require_finite(self.kp, f"{self.name}.kp", min_val=0.1, max_val=10000.0)
        _require_finite(self.kd, f"{self.name}.kd", min_val=0.0, max_val=1000.0)
        _require_finite(self.damping, f"{self.name}.damping", min_val=0.0, max_val=500.0)
        _require_finite(self.armature, f"{self.name}.armature", min_val=0.0, max_val=20.0)
        _require_finite(self.friction_mu, f"{self.name}.friction_mu", min_val=0.0, max_val=100.0)
        _require_finite(self.contact_stiffness_n_m, f"{self.name}.contact_stiffness_n_m", min_val=10.0, max_val=1e7)
        _require_finite(self.effort_limit_nm, f"{self.name}.effort_limit_nm", min_val=0.1, max_val=2000.0)
        lo = _require_finite(self.lower_rad, f"{self.name}.lower_rad", min_val=-20.0, max_val=20.0)
        hi = _require_finite(self.upper_rad, f"{self.name}.upper_rad", min_val=-20.0, max_val=20.0)
        if lo >= hi:
            raise ValueError(f"{self.name}.lower_rad ({lo}) must be strictly less than upper_rad ({hi})")
        _require_finite(self.gravity_torque_nm, f"{self.name}.gravity_torque_nm", min_val=-200.0, max_val=200.0)
        _require_finite(self.slew_rate_rad_s, f"{self.name}.slew_rate_rad_s", min_val=0.01, max_val=50.0)

    def to_nexus_controller_entry(self) -> dict[str, Any]:
        """Return a controller recipe entry directly compatible with `nexus_physics.py`."""
        return {
            "name": self.name,
            "kp": float(self.kp),
            "kd": float(self.kd),
            "effort": float(self.effort_limit_nm),
            "armature": float(self.armature),
            "damping": float(self.damping),
            "lower": float(self.lower_rad),
            "upper": float(self.upper_rad),
        }

    def to_dict(self) -> dict[str, Any]:
        return {
            "name": self.name,
            "mass_kg": float(self.mass_kg),
            "inertia_kgm2": float(self.inertia_kgm2),
            "kp": float(self.kp),
            "kd": float(self.kd),
            "damping": float(self.damping),
            "armature": float(self.armature),
            "friction_mu": float(self.friction_mu),
            "contact_stiffness_n_m": float(self.contact_stiffness_n_m),
            "effort_limit_nm": float(self.effort_limit_nm),
            "lower_rad": float(self.lower_rad),
            "upper_rad": float(self.upper_rad),
            "gravity_torque_nm": float(self.gravity_torque_nm),
            "slew_rate_rad_s": float(self.slew_rate_rad_s),
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> ArmJointPhysicsParams:
        obj = cls(
            name=str(data["name"]),
            mass_kg=float(data["mass_kg"]),
            inertia_kgm2=float(data["inertia_kgm2"]),
            kp=float(data["kp"]),
            kd=float(data["kd"]),
            damping=float(data["damping"]),
            armature=float(data["armature"]),
            friction_mu=float(data["friction_mu"]),
            contact_stiffness_n_m=float(data["contact_stiffness_n_m"]),
            effort_limit_nm=float(data["effort_limit_nm"]),
            lower_rad=float(data["lower_rad"]),
            upper_rad=float(data["upper_rad"]),
            gravity_torque_nm=float(data.get("gravity_torque_nm", 0.0)),
            slew_rate_rad_s=float(data.get("slew_rate_rad_s", 3.0)),
        )
        obj.validate()
        return obj


@dataclass
class PhysicsCalibrationProfile:
    """Versioned, auditable physics parameter profile for chassis + robotic arm."""

    robot_type: str
    profile_version: str
    parameter_source: str
    evidence_class: str
    chassis: ChassisPhysicsParams | None = None
    arm_joints: list[ArmJointPhysicsParams] = field(default_factory=list)
    source_uri: str = ""
    parent_sha256: str = ""
    calibration_timestamp_utc: str = ""
    notes: str = ""
    schema: str = SCHEMA_VERSION
    content_sha256: str = ""

    def __post_init__(self) -> None:
        if not self.calibration_timestamp_utc:
            self.calibration_timestamp_utc = datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
        self.validate()
        if not self.content_sha256:
            self.content_sha256 = self.compute_sha256()

    def validate(self) -> None:
        if self.schema != SCHEMA_VERSION:
            raise ValueError(f"Unsupported profile schema {self.schema!r}, expected {SCHEMA_VERSION!r}")
        if not isinstance(self.robot_type, str) or not self.robot_type.strip():
            raise ValueError("robot_type must be a non-empty string")
        if not isinstance(self.profile_version, str) or not self.profile_version.strip():
            raise ValueError("profile_version must be a non-empty string")
        if self.parameter_source not in ALLOWED_PARAMETER_SOURCES:
            raise ValueError(f"parameter_source must be one of {ALLOWED_PARAMETER_SOURCES}")
        if self.evidence_class not in ALLOWED_EVIDENCE_CLASSES:
            raise ValueError(f"evidence_class must be one of {ALLOWED_EVIDENCE_CLASSES}")
        if self.chassis is None and not self.arm_joints:
            raise ValueError("Profile must define at least one of chassis or arm_joints")
        if self.chassis is not None:
            self.chassis.validate()
        seen: set[str] = set()
        for joint in self.arm_joints:
            joint.validate()
            if joint.name in seen:
                raise ValueError(f"Duplicate arm joint name in profile: {joint.name}")
            seen.add(joint.name)

    def arm_joint_map(self) -> dict[str, ArmJointPhysicsParams]:
        return {joint.name: joint for joint in self.arm_joints}

    def to_nexus_controller_overrides(self) -> dict[str, dict[str, Any]]:
        """Map arm joint names to Studio `nexus_physics.py` controller recipes."""
        return {joint.name: joint.to_nexus_controller_entry() for joint in self.arm_joints}

    def compute_sha256(self) -> str:
        return _canonical_sha256(self.to_dict(include_sha256=False))

    def to_dict(self, *, include_sha256: bool = True) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "schema": self.schema,
            "robot_type": self.robot_type,
            "profile_version": self.profile_version,
            "parameter_source": self.parameter_source,
            "evidence_class": self.evidence_class,
            "source_uri": self.source_uri,
            "parent_sha256": self.parent_sha256,
            "calibration_timestamp_utc": self.calibration_timestamp_utc,
            "notes": self.notes,
            "chassis": self.chassis.to_dict() if self.chassis is not None else None,
            "arm_joints": [joint.to_dict() for joint in self.arm_joints],
        }
        if include_sha256:
            payload["content_sha256"] = _canonical_sha256(payload)
        return payload

    def save_json(self, path: str | Path) -> Path:
        target = Path(path)
        target.parent.mkdir(parents=True, exist_ok=True)
        payload = self.to_dict(include_sha256=True)
        self.content_sha256 = payload["content_sha256"]
        target.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        return target

    @classmethod
    def from_dict(cls, data: dict[str, Any], *, verify_sha256: bool = True) -> PhysicsCalibrationProfile:
        if not isinstance(data, dict):
            raise TypeError("Profile JSON must be an object")
        declared_sha = str(data.get("content_sha256", "")).strip()
        if verify_sha256 and declared_sha:
            expected_sha = _canonical_sha256(data)
            if declared_sha != expected_sha:
                raise ValueError(
                    f"Profile content_sha256 mismatch: declared={declared_sha[:12]} expected={expected_sha[:12]}"
                )
        chassis_raw = data.get("chassis")
        chassis = ChassisPhysicsParams.from_dict(chassis_raw) if chassis_raw is not None else None
        arm_joints = [ArmJointPhysicsParams.from_dict(item) for item in data.get("arm_joints", [])]
        profile = cls(
            schema=str(data.get("schema", SCHEMA_VERSION)),
            robot_type=str(data["robot_type"]),
            profile_version=str(data["profile_version"]),
            parameter_source=str(data["parameter_source"]),
            evidence_class=str(data["evidence_class"]),
            chassis=chassis,
            arm_joints=arm_joints,
            source_uri=str(data.get("source_uri", "")),
            parent_sha256=str(data.get("parent_sha256", "")),
            calibration_timestamp_utc=str(data.get("calibration_timestamp_utc", "")),
            notes=str(data.get("notes", "")),
            content_sha256=declared_sha,
        )
        return profile

    @classmethod
    def load_json(cls, path: str | Path, *, verify_sha256: bool = True) -> PhysicsCalibrationProfile:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
        return cls.from_dict(data, verify_sha256=verify_sha256)


@dataclass(frozen=True)
class ChassisTrace:
    """Measured or reference trajectory for mobile chassis identification."""

    dt_s: float
    cmd_vx: np.ndarray
    cmd_wz: np.ndarray
    meas_vx: np.ndarray
    meas_wz: np.ndarray
    initial_vx: float = 0.0
    initial_wz: float = 0.0

    def validate(self) -> None:
        _require_finite(self.dt_s, "chassis_trace.dt_s", min_val=1e-4, max_val=0.2)
        lengths = {len(self.cmd_vx), len(self.cmd_wz), len(self.meas_vx), len(self.meas_wz)}
        if len(lengths) != 1 or next(iter(lengths)) < 5:
            raise ValueError("ChassisTrace arrays must have equal length >= 5")


@dataclass(frozen=True)
class ArmJointTrace:
    """Measured or reference trajectory for a single robotic arm joint."""

    joint_name: str
    dt_s: float
    q_cmd: np.ndarray
    q_meas: np.ndarray
    dq_meas: np.ndarray | None = None
    initial_q: float = 0.0
    initial_dq: float = 0.0

    def validate(self) -> None:
        _require_finite(self.dt_s, f"arm_trace[{self.joint_name}].dt_s", min_val=1e-4, max_val=0.1)
        if len(self.q_cmd) != len(self.q_meas) or len(self.q_cmd) < 5:
            raise ValueError(f"ArmJointTrace[{self.joint_name}] arrays must have equal length >= 5")
        if self.dq_meas is not None and len(self.dq_meas) != len(self.q_cmd):
            raise ValueError(f"ArmJointTrace[{self.joint_name}].dq_meas length mismatch")


def simulate_chassis(
    params: ChassisPhysicsParams,
    cmd_vx: np.ndarray,
    cmd_wz: np.ndarray,
    dt_s: float,
    *,
    initial_vx: float = 0.0,
    initial_wz: float = 0.0,
) -> dict[str, np.ndarray]:
    """Simulate planar longitudinal and yaw velocity dynamics for a wheeled chassis."""
    n = len(cmd_vx)
    vx = np.empty(n, dtype=np.float64)
    wz = np.empty(n, dtype=np.float64)
    x = np.empty(n, dtype=np.float64)
    y = np.empty(n, dtype=np.float64)
    yaw = np.empty(n, dtype=np.float64)

    cur_vx = float(initial_vx)
    cur_wz = float(initial_wz)
    cur_x = 0.0
    cur_y = 0.0
    cur_yaw = 0.0

    mass = float(params.mass_kg)
    izz = float(params.inertia_kgm2[2])
    mu = float(params.friction_mu)
    c_lin = float(params.viscous_drag_n_s_m)
    c_yaw = float(params.yaw_damping_nm_s_rad)
    k_lin = float(params.drive_gain_n_per_mps)
    k_yaw = float(params.yaw_gain_nm_per_radps)
    f_max = float(params.max_drive_force_n)
    tau_max = float(params.max_yaw_torque_nm)
    v_max = float(params.max_linear_vel_m_s)
    w_max = float(params.max_angular_vel_rad_s)
    normal_n = mass * GRAVITY_M_S2
    yaw_arm = 0.25 * float(params.track_width_m)

    for i in range(n):
        vx[i] = cur_vx
        wz[i] = cur_wz
        x[i] = cur_x
        y[i] = cur_y
        yaw[i] = cur_yaw

        f_cmd = float(np.clip(k_lin * (float(cmd_vx[i]) - cur_vx), -f_max, f_max))
        f_fric = mu * normal_n * math.tanh(cur_vx / 0.05)
        f_drag = c_lin * cur_vx
        ax = (f_cmd - f_fric - f_drag) / mass

        tau_cmd = float(np.clip(k_yaw * (float(cmd_wz[i]) - cur_wz), -tau_max, tau_max))
        tau_fric = mu * normal_n * yaw_arm * math.tanh(cur_wz / 0.05)
        tau_damp = c_yaw * cur_wz
        alpha = (tau_cmd - tau_fric - tau_damp) / izz

        cur_vx = float(np.clip(cur_vx + ax * dt_s, -v_max, v_max))
        cur_wz = float(np.clip(cur_wz + alpha * dt_s, -w_max, w_max))
        cur_yaw += cur_wz * dt_s
        cur_x += cur_vx * math.cos(cur_yaw) * dt_s
        cur_y += cur_vx * math.sin(cur_yaw) * dt_s

    return {"vx": vx, "wz": wz, "x": x, "y": y, "yaw": yaw}


def simulate_arm_joint(
    joint: ArmJointPhysicsParams,
    q_cmd: np.ndarray,
    dt_s: float,
    *,
    initial_q: float = 0.0,
    initial_dq: float = 0.0,
) -> dict[str, np.ndarray]:
    """Simulate a single robotic arm joint with PD, damping, friction, armature & limits."""
    n = len(q_cmd)
    q = np.empty(n, dtype=np.float64)
    dq = np.empty(n, dtype=np.float64)

    cur_q = float(np.clip(initial_q, joint.lower_rad, joint.upper_rad))
    cur_dq = float(initial_dq)
    i_eff = max(float(joint.inertia_kgm2) + float(joint.armature), 1e-4)
    kp = float(joint.kp)
    kd = float(joint.kd)
    damping = float(joint.damping)
    fric = float(joint.friction_mu)
    effort = float(joint.effort_limit_nm)
    grav = float(joint.gravity_torque_nm)
    lo = float(joint.lower_rad)
    hi = float(joint.upper_rad)

    substeps = max(1, math.ceil(dt_s / 0.0025))
    sub_dt = dt_s / substeps

    for i in range(n):
        q[i] = cur_q
        dq[i] = cur_dq
        target = float(np.clip(q_cmd[i], lo, hi))
        for _ in range(substeps):
            tau_pd = float(np.clip(kp * (target - cur_q) - kd * cur_dq, -effort, effort))
            tau_loss = damping * cur_dq + fric * math.tanh(cur_dq / 0.03) + grav * math.cos(cur_q)
            ddq = (tau_pd - tau_loss) / i_eff
            cur_dq += ddq * sub_dt
            cur_q += cur_dq * sub_dt
            if cur_q < lo:
                cur_q = lo
                cur_dq = max(cur_dq, 0.0)
            elif cur_q > hi:
                cur_q = hi
                cur_dq = min(cur_dq, 0.0)

    return {"q": q, "dq": dq}


def _bounded_levenberg_marquardt(
    residual_fn,
    x0: np.ndarray,
    lower: np.ndarray,
    upper: np.ndarray,
    *,
    max_iters: int = 35,
    tol: float = 1e-7,
) -> tuple[np.ndarray, int]:
    """Deterministic pure-NumPy bounded Levenberg-Marquardt nonlinear least-squares solver."""
    x = np.clip(np.asarray(x0, dtype=np.float64), lower, upper)
    span = np.maximum(upper - lower, 1e-6)
    r = residual_fn(x)
    cost = 0.5 * float(np.dot(r, r))
    lam = 1e-2
    iters_done = 0

    for iteration in range(1, max_iters + 1):
        iters_done = iteration
        jac = np.empty((len(r), len(x)), dtype=np.float64)
        for j in range(len(x)):
            step = max(1e-5 * span[j], 1e-6 * max(abs(x[j]), 1.0))
            x_plus = x.copy()
            x_minus = x.copy()
            x_plus[j] = min(upper[j], x[j] + step)
            x_minus[j] = max(lower[j], x[j] - step)
            denom = x_plus[j] - x_minus[j]
            if denom <= 1e-12:
                jac[:, j] = 0.0
            else:
                jac[:, j] = (residual_fn(x_plus) - residual_fn(x_minus)) / denom

        jtj = jac.T @ jac
        g = jac.T @ r
        if float(np.linalg.norm(g, ord=np.inf)) < tol:
            break

        diag = np.maximum(np.diag(jtj), 1e-6)
        accepted = False
        for _ in range(10):
            lhs = jtj + lam * np.diag(diag)
            try:
                delta = -np.linalg.solve(lhs, g)
            except np.linalg.LinAlgError:
                lam *= 10.0
                continue
            cand = np.clip(x + delta, lower, upper)
            cand_r = residual_fn(cand)
            cand_cost = 0.5 * float(np.dot(cand_r, cand_r))
            if cand_cost < cost:
                improvement = cost - cand_cost
                x = cand
                r = cand_r
                cost = cand_cost
                lam = max(lam * 0.3, 1e-7)
                accepted = True
                if improvement <= tol * max(1.0, cost):
                    return x, iters_done
                break
            lam = min(lam * 5.0, 1e7)
        if not accepted:
            break

    return x, iters_done


def _rmse(actual: np.ndarray, ref: np.ndarray) -> float:
    diff = np.asarray(actual, dtype=np.float64) - np.asarray(ref, dtype=np.float64)
    return float(np.sqrt(np.mean(diff * diff)))


def _max_abs_err(actual: np.ndarray, ref: np.ndarray) -> float:
    return float(np.max(np.abs(np.asarray(actual, dtype=np.float64) - np.asarray(ref, dtype=np.float64))))


def _reduction_pct(before: float, after: float) -> float:
    if before <= 1e-12:
        return 0.0
    return float((before - after) / before * 100.0)


@dataclass
class ParameterDiff:
    name: str
    before: float
    after: float
    unit: str
    bounds: tuple[float, float]

    def to_dict(self) -> dict[str, Any]:
        return {
            "name": self.name,
            "before": round(float(self.before), 6),
            "after": round(float(self.after), 6),
            "delta": round(float(self.after - self.before), 6),
            "unit": self.unit,
            "bounds": [float(self.bounds[0]), float(self.bounds[1])],
        }


@dataclass
class ChannelErrorMetrics:
    channel: str
    unit: str
    before_rmse: float
    after_rmse: float
    before_max_err: float
    after_max_err: float
    rmse_reduction_pct: float
    target_rmse: float
    passed: bool

    def to_dict(self) -> dict[str, Any]:
        return {
            "channel": self.channel,
            "unit": self.unit,
            "before_rmse": round(float(self.before_rmse), 6),
            "after_rmse": round(float(self.after_rmse), 6),
            "before_max_err": round(float(self.before_max_err), 6),
            "after_max_err": round(float(self.after_max_err), 6),
            "rmse_reduction_pct": round(float(self.rmse_reduction_pct), 2),
            "target_rmse": float(self.target_rmse),
            "passed": bool(self.passed),
        }


@dataclass
class CalibrationReport:
    robot_type: str
    before_profile_version: str
    after_profile_version: str
    before_sha256: str
    after_sha256: str
    parameter_source: str
    evidence_class: str
    parameter_diffs: list[ParameterDiff]
    channel_metrics: list[ChannelErrorMetrics]
    passed: bool
    iterations: dict[str, int]
    what_is_not_proven: list[str]
    schema: str = REPORT_SCHEMA_VERSION

    def to_dict(self) -> dict[str, Any]:
        return {
            "schema": self.schema,
            "robot_type": self.robot_type,
            "before_profile_version": self.before_profile_version,
            "after_profile_version": self.after_profile_version,
            "before_sha256": self.before_sha256,
            "after_sha256": self.after_sha256,
            "parameter_source": self.parameter_source,
            "evidence_class": self.evidence_class,
            "passed": bool(self.passed),
            "iterations": dict(self.iterations),
            "parameter_diffs": [d.to_dict() for d in self.parameter_diffs],
            "channel_metrics": [m.to_dict() for m in self.channel_metrics],
            "what_is_not_proven": list(self.what_is_not_proven),
        }

    def to_markdown(self) -> str:
        lines = [
            f"# Physics Parameter Calibration Report — `{self.robot_type}`",
            "",
            f"- **Verdict**: `{'PASS' if self.passed else 'FAIL'}`",
            f"- **Evidence Class**: `{self.evidence_class}` (`parameter_source={self.parameter_source}`)",
            f"- **Profile Version**: `{self.before_profile_version}` → `{self.after_profile_version}`",
            f"- **Profile SHA-256**: `{self.before_sha256[:12]}` → `{self.after_sha256[:12]}`",
            "",
            "## Before vs. After Trajectory Error Comparison",
            "",
            "| Channel | Unit | Before RMSE | After RMSE | Reduction (%) | Before Max Err | After Max Err | Target RMSE | Status |",
            "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |",
        ]
        for m in self.channel_metrics:
            lines.append(
                f"| `{m.channel}` | {m.unit} | {m.before_rmse:.5f} | {m.after_rmse:.5f} | "
                f"{m.rmse_reduction_pct:.2f}% | {m.before_max_err:.5f} | {m.after_max_err:.5f} | "
                f"{m.target_rmse:.4f} | {'PASS' if m.passed else 'FAIL'} |"
            )
        lines.extend(
            [
                "",
                "## Calibrated Parameters",
                "",
                "| Parameter | Unit | Before | After | Delta | Bounds |",
                "| --- | --- | ---: | ---: | ---: | --- |",
            ]
        )
        for d in self.parameter_diffs:
            lines.append(
                f"| `{d.name}` | {d.unit} | {d.before:.5f} | {d.after:.5f} | "
                f"{d.after - d.before:+.5f} | [{d.bounds[0]:.4g}, {d.bounds[1]:.4g}] |"
            )
        lines.extend(["", "## What Is Not Proven", ""])
        for item in self.what_is_not_proven:
            lines.append(f"- {item}")
        return "\n".join(lines) + "\n"

    def save_bundle(self, output_dir: str | Path, calibrated_profile: PhysicsCalibrationProfile) -> dict[str, Path]:
        out = Path(output_dir)
        out.mkdir(parents=True, exist_ok=True)
        profile_path = calibrated_profile.save_json(out / f"{self.robot_type}_calibrated_profile.json")
        report_json_path = out / f"{self.robot_type}_calibration_report.json"
        report_md_path = out / f"{self.robot_type}_calibration_report.md"
        report_json_path.write_text(
            json.dumps(self.to_dict(), indent=2, ensure_ascii=False) + "\n",
            encoding="utf-8",
        )
        report_md_path.write_text(self.to_markdown(), encoding="utf-8")
        return {
            "profile_json": profile_path,
            "report_json": report_json_path,
            "report_md": report_md_path,
        }


def calibrate_chassis(
    initial: ChassisPhysicsParams,
    trace: ChassisTrace,
    *,
    target_vx_rmse: float = 0.03,
    target_wz_rmse: float = 0.04,
    min_reduction_pct: float = 20.0,
    max_iters: int = 35,
) -> tuple[ChassisPhysicsParams, list[ParameterDiff], list[ChannelErrorMetrics], int]:
    """Fit mobile chassis mass, friction, drag, yaw inertia & yaw damping to a measured trace."""
    initial.validate()
    trace.validate()
    before_sim = simulate_chassis(
        initial,
        trace.cmd_vx,
        trace.cmd_wz,
        trace.dt_s,
        initial_vx=trace.initial_vx,
        initial_wz=trace.initial_wz,
    )

    x0 = np.array(
        [
            initial.mass_kg,
            initial.friction_mu,
            initial.viscous_drag_n_s_m,
            initial.inertia_kgm2[2],
            initial.yaw_damping_nm_s_rad,
        ],
        dtype=np.float64,
    )
    lower = np.array(
        [
            max(1.0, initial.mass_kg * 0.25),
            0.0,
            0.0,
            max(0.05, initial.inertia_kgm2[2] * 0.2),
            0.0,
        ],
        dtype=np.float64,
    )
    upper = np.array(
        [
            min(500.0, initial.mass_kg * 3.0),
            1.2,
            max(80.0, initial.viscous_drag_n_s_m * 8.0 + 20.0),
            min(200.0, initial.inertia_kgm2[2] * 4.0),
            max(40.0, initial.yaw_damping_nm_s_rad * 8.0 + 10.0),
        ],
        dtype=np.float64,
    )

    def _with_vec(vec: np.ndarray) -> ChassisPhysicsParams:
        cand = deepcopy(initial)
        cand.mass_kg = float(vec[0])
        cand.friction_mu = float(vec[1])
        cand.viscous_drag_n_s_m = float(vec[2])
        cand.inertia_kgm2 = [initial.inertia_kgm2[0], initial.inertia_kgm2[1], float(vec[3])]
        cand.yaw_damping_nm_s_rad = float(vec[4])
        return cand

    def _residual(vec: np.ndarray) -> np.ndarray:
        sim = simulate_chassis(
            _with_vec(vec),
            trace.cmd_vx,
            trace.cmd_wz,
            trace.dt_s,
            initial_vx=trace.initial_vx,
            initial_wz=trace.initial_wz,
        )
        return np.concatenate([sim["vx"] - trace.meas_vx, sim["wz"] - trace.meas_wz])

    opt_x, iters = _bounded_levenberg_marquardt(_residual, x0, lower, upper, max_iters=max_iters)
    calibrated = _with_vec(opt_x)
    calibrated.validate()
    after_sim = simulate_chassis(
        calibrated,
        trace.cmd_vx,
        trace.cmd_wz,
        trace.dt_s,
        initial_vx=trace.initial_vx,
        initial_wz=trace.initial_wz,
    )

    param_specs = [
        ("chassis.mass_kg", initial.mass_kg, calibrated.mass_kg, "kg", (lower[0], upper[0])),
        ("chassis.friction_mu", initial.friction_mu, calibrated.friction_mu, "1", (lower[1], upper[1])),
        ("chassis.viscous_drag_n_s_m", initial.viscous_drag_n_s_m, calibrated.viscous_drag_n_s_m, "N*s/m", (lower[2], upper[2])),
        ("chassis.inertia_kgm2.izz", initial.inertia_kgm2[2], calibrated.inertia_kgm2[2], "kg*m^2", (lower[3], upper[3])),
        ("chassis.yaw_damping_nm_s_rad", initial.yaw_damping_nm_s_rad, calibrated.yaw_damping_nm_s_rad, "N*m*s/rad", (lower[4], upper[4])),
    ]
    diffs = [ParameterDiff(name=n, before=b, after=a, unit=u, bounds=bnd) for n, b, a, u, bnd in param_specs]

    metrics: list[ChannelErrorMetrics] = []
    for channel, unit, target in (
        ("chassis.vx", "m/s", target_vx_rmse),
        ("chassis.wz", "rad/s", target_wz_rmse),
    ):
        key = channel.split(".")[1]
        ref = trace.meas_vx if key == "vx" else trace.meas_wz
        b_rmse = _rmse(before_sim[key], ref)
        a_rmse = _rmse(after_sim[key], ref)
        red = _reduction_pct(b_rmse, a_rmse)
        ok = (a_rmse <= target) and (a_rmse < b_rmse) and (red >= min_reduction_pct or b_rmse <= target)
        metrics.append(
            ChannelErrorMetrics(
                channel=channel,
                unit=unit,
                before_rmse=b_rmse,
                after_rmse=a_rmse,
                before_max_err=_max_abs_err(before_sim[key], ref),
                after_max_err=_max_abs_err(after_sim[key], ref),
                rmse_reduction_pct=red,
                target_rmse=target,
                passed=ok,
            )
        )
    return calibrated, diffs, metrics, iters


def calibrate_arm_joint(
    initial: ArmJointPhysicsParams,
    trace: ArmJointTrace,
    *,
    target_q_rmse: float = 0.015,
    min_reduction_pct: float = 20.0,
    max_iters: int = 35,
) -> tuple[ArmJointPhysicsParams, list[ParameterDiff], ChannelErrorMetrics, int]:
    """Fit a single arm joint's PD gains, damping, Coulomb friction & armature."""
    initial.validate()
    trace.validate()
    before_sim = simulate_arm_joint(
        initial,
        trace.q_cmd,
        trace.dt_s,
        initial_q=trace.initial_q,
        initial_dq=trace.initial_dq,
    )

    x0 = np.array(
        [initial.kp, initial.kd, initial.damping, initial.friction_mu, initial.armature],
        dtype=np.float64,
    )
    lower = np.array(
        [
            max(1.0, initial.kp * 0.2),
            0.0,
            0.0,
            0.0,
            0.0,
        ],
        dtype=np.float64,
    )
    upper = np.array(
        [
            min(5000.0, initial.kp * 3.5),
            min(300.0, max(initial.kd * 5.0, 20.0)),
            min(200.0, max(initial.damping * 8.0 + 5.0, 15.0)),
            min(40.0, max(initial.friction_mu * 8.0 + 3.0, 10.0)),
            min(5.0, max(initial.armature * 5.0 + 0.1, 0.5)),
        ],
        dtype=np.float64,
    )

    def _with_vec(vec: np.ndarray) -> ArmJointPhysicsParams:
        cand = deepcopy(initial)
        cand.kp = float(vec[0])
        cand.kd = float(vec[1])
        cand.damping = float(vec[2])
        cand.friction_mu = float(vec[3])
        cand.armature = float(vec[4])
        return cand

    def _residual(vec: np.ndarray) -> np.ndarray:
        sim = simulate_arm_joint(
            _with_vec(vec),
            trace.q_cmd,
            trace.dt_s,
            initial_q=trace.initial_q,
            initial_dq=trace.initial_dq,
        )
        if trace.dq_meas is not None:
            return np.concatenate([sim["q"] - trace.q_meas, 0.15 * (sim["dq"] - trace.dq_meas)])
        return sim["q"] - trace.q_meas

    opt_x, iters = _bounded_levenberg_marquardt(_residual, x0, lower, upper, max_iters=max_iters)
    calibrated = _with_vec(opt_x)
    calibrated.validate()
    after_sim = simulate_arm_joint(
        calibrated,
        trace.q_cmd,
        trace.dt_s,
        initial_q=trace.initial_q,
        initial_dq=trace.initial_dq,
    )

    prefix = f"arm.{initial.name}"
    param_specs = [
        (f"{prefix}.kp", initial.kp, calibrated.kp, "N*m/rad", (lower[0], upper[0])),
        (f"{prefix}.kd", initial.kd, calibrated.kd, "N*m*s/rad", (lower[1], upper[1])),
        (f"{prefix}.damping", initial.damping, calibrated.damping, "N*m*s/rad", (lower[2], upper[2])),
        (f"{prefix}.friction_mu", initial.friction_mu, calibrated.friction_mu, "N*m", (lower[3], upper[3])),
        (f"{prefix}.armature", initial.armature, calibrated.armature, "kg*m^2", (lower[4], upper[4])),
    ]
    diffs = [ParameterDiff(name=n, before=b, after=a, unit=u, bounds=bnd) for n, b, a, u, bnd in param_specs]

    b_rmse = _rmse(before_sim["q"], trace.q_meas)
    a_rmse = _rmse(after_sim["q"], trace.q_meas)
    red = _reduction_pct(b_rmse, a_rmse)
    ok = (a_rmse <= target_q_rmse) and (a_rmse < b_rmse) and (red >= min_reduction_pct or b_rmse <= target_q_rmse)
    metric = ChannelErrorMetrics(
        channel=f"{prefix}.q",
        unit="rad",
        before_rmse=b_rmse,
        after_rmse=a_rmse,
        before_max_err=_max_abs_err(before_sim["q"], trace.q_meas),
        after_max_err=_max_abs_err(after_sim["q"], trace.q_meas),
        rmse_reduction_pct=red,
        target_rmse=target_q_rmse,
        passed=ok,
    )
    return calibrated, diffs, metric, iters


def calibrate_profile(
    profile: PhysicsCalibrationProfile,
    *,
    chassis_trace: ChassisTrace | None = None,
    arm_traces: list[ArmJointTrace] | None = None,
    new_version: str | None = None,
    evidence_class: str = "SIM_CALIBRATED",
    parameter_source: str = "sim_calibrated",
    source_uri: str = "",
) -> tuple[PhysicsCalibrationProfile, CalibrationReport]:
    """Run end-to-end chassis and/or arm residual calibration and emit an auditable report."""
    profile.validate()
    if chassis_trace is None and not arm_traces:
        raise ValueError("Provide at least chassis_trace or arm_traces to calibrate")

    before_sha = profile.compute_sha256()
    next_version = new_version or f"{profile.profile_version}-cal"
    cal_chassis = deepcopy(profile.chassis)
    cal_joints = [deepcopy(j) for j in profile.arm_joints]
    joint_index = {j.name: idx for idx, j in enumerate(cal_joints)}

    all_diffs: list[ParameterDiff] = []
    all_metrics: list[ChannelErrorMetrics] = []
    iterations: dict[str, int] = {}

    if chassis_trace is not None:
        if cal_chassis is None:
            raise ValueError("Profile has no chassis section to calibrate")
        cal_chassis, c_diffs, c_metrics, c_iters = calibrate_chassis(cal_chassis, chassis_trace)
        all_diffs.extend(c_diffs)
        all_metrics.extend(c_metrics)
        iterations["chassis"] = c_iters

    for trace in arm_traces or []:
        if trace.joint_name not in joint_index:
            raise ValueError(f"Arm trace references unknown joint {trace.joint_name!r}")
        idx = joint_index[trace.joint_name]
        cal_joint, j_diffs, j_metric, j_iters = calibrate_arm_joint(cal_joints[idx], trace)
        cal_joints[idx] = cal_joint
        all_diffs.extend(j_diffs)
        all_metrics.append(j_metric)
        iterations[f"arm.{trace.joint_name}"] = j_iters

    calibrated = PhysicsCalibrationProfile(
        robot_type=profile.robot_type,
        profile_version=next_version,
        parameter_source=parameter_source,
        evidence_class=evidence_class,
        chassis=cal_chassis,
        arm_joints=cal_joints,
        source_uri=source_uri or profile.source_uri,
        parent_sha256=before_sha,
        notes=f"Calibrated from {profile.profile_version} ({before_sha[:12]}).",
    )
    after_sha = calibrated.compute_sha256()
    calibrated.content_sha256 = after_sha

    not_proven = [
        "Does NOT prove physical robot hardware safety or contact stability on real floors/workpieces.",
    ]
    if evidence_class != "HARDWARE_IDENTIFIED":
        not_proven.append(
            "Calibrated against simulation/synthetic reference traces (SIM_CALIBRATED); "
            "Phase 3 real-robot logged-trace identification is still required before field sign-off."
        )

    report = CalibrationReport(
        robot_type=profile.robot_type,
        before_profile_version=profile.profile_version,
        after_profile_version=calibrated.profile_version,
        before_sha256=before_sha,
        after_sha256=after_sha,
        parameter_source=parameter_source,
        evidence_class=evidence_class,
        parameter_diffs=all_diffs,
        channel_metrics=all_metrics,
        passed=bool(all_metrics) and all(m.passed for m in all_metrics),
        iterations=iterations,
        what_is_not_proven=not_proven,
    )
    return calibrated, report


def build_demo_reference_traces(
    nominal: PhysicsCalibrationProfile,
    *,
    dt_s: float = 0.01,
    steps: int = 220,
    seed: int = 42,
) -> tuple[ChassisTrace | None, list[ArmJointTrace]]:
    """Build deterministic perturbed reference traces simulating real-vs-nominal physics drift."""
    rng = np.random.default_rng(seed)
    t = np.arange(steps, dtype=np.float64) * dt_s

    chassis_trace: ChassisTrace | None = None
    if nominal.chassis is not None:
        true_chassis = deepcopy(nominal.chassis)
        true_chassis.mass_kg = nominal.chassis.mass_kg * 1.28
        true_chassis.friction_mu = min(0.65, nominal.chassis.friction_mu + 0.14)
        true_chassis.viscous_drag_n_s_m = nominal.chassis.viscous_drag_n_s_m * 1.65 + 4.0
        true_chassis.inertia_kgm2 = [
            nominal.chassis.inertia_kgm2[0],
            nominal.chassis.inertia_kgm2[1],
            nominal.chassis.inertia_kgm2[2] * 1.32,
        ]
        true_chassis.yaw_damping_nm_s_rad = nominal.chassis.yaw_damping_nm_s_rad * 1.7 + 1.2

        cmd_vx = np.where(t < 0.8, 0.85, np.where(t < 1.5, -0.45, 0.65 * np.sin(2.4 * t)))
        cmd_wz = np.where(t < 0.7, 0.60, np.where(t < 1.4, -0.55, 0.50 * np.cos(2.0 * t)))
        sim = simulate_chassis(true_chassis, cmd_vx, cmd_wz, dt_s)
        chassis_trace = ChassisTrace(
            dt_s=dt_s,
            cmd_vx=cmd_vx,
            cmd_wz=cmd_wz,
            meas_vx=sim["vx"] + rng.normal(0.0, 0.002, size=steps),
            meas_wz=sim["wz"] + rng.normal(0.0, 0.002, size=steps),
        )

    arm_traces: list[ArmJointTrace] = []
    for idx, joint in enumerate(nominal.arm_joints[:2]):
        true_joint = deepcopy(joint)
        true_joint.kp = joint.kp * 0.72
        true_joint.kd = joint.kd * 1.45 + 0.6
        true_joint.damping = joint.damping * 1.8 + 0.5
        true_joint.friction_mu = joint.friction_mu + 0.45
        true_joint.armature = joint.armature * 1.35 + 0.015

        mid = 0.5 * (joint.lower_rad + joint.upper_rad)
        amp = min(0.45, 0.25 * (joint.upper_rad - joint.lower_rad))
        phase = 0.4 * idx
        q_cmd = mid + amp * (0.65 * np.sin(2.6 * t + phase) + 0.35 * np.sign(np.sin(1.2 * t + phase)))
        q_cmd = np.clip(q_cmd, joint.lower_rad + 0.02, joint.upper_rad - 0.02)
        sim = simulate_arm_joint(true_joint, q_cmd, dt_s, initial_q=float(q_cmd[0]))
        arm_traces.append(
            ArmJointTrace(
                joint_name=joint.name,
                dt_s=dt_s,
                q_cmd=q_cmd,
                q_meas=sim["q"] + rng.normal(0.0, 0.0008, size=steps),
                dq_meas=sim["dq"] + rng.normal(0.0, 0.003, size=steps),
                initial_q=float(q_cmd[0]),
            )
        )
    return chassis_trace, arm_traces


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="F-06.3 chassis & robotic arm physics calibration CLI")
    parser.add_argument("--profile", type=str, default="", help="Path to nominal physics calibration profile JSON")
    parser.add_argument(
        "--robot",
        choices=("dora_max", "g1_23dof"),
        default="dora_max",
        help="Built-in nominal robot profile to load when --profile is omitted",
    )
    parser.add_argument("--demo-calibration", action="store_true", help="Run synthetic drift demo calibration")
    parser.add_argument("--output-dir", type=str, default="", help="Optional directory to save profile + JSON/MD reports")
    args = parser.parse_args(argv)

    profile_path = Path(args.profile) if args.profile else DEFAULT_PROFILES_DIR / f"{args.robot}_nominal.json"
    nominal = PhysicsCalibrationProfile.load_json(profile_path, verify_sha256=True)

    if not args.demo_calibration:
        print(json.dumps({"loaded": str(profile_path), "robot_type": nominal.robot_type, "sha256": nominal.compute_sha256()}, indent=2))
        return 0

    chassis_trace, arm_traces = build_demo_reference_traces(nominal)
    calibrated, report = calibrate_profile(
        nominal,
        chassis_trace=chassis_trace,
        arm_traces=arm_traces,
        new_version=f"{nominal.profile_version}-simcal.1",
        evidence_class="SIM_CALIBRATED",
        parameter_source="sim_calibrated",
        source_uri=f"demo://{nominal.robot_type}/perturbed-sim-trace",
    )
    if args.output_dir:
        report.save_bundle(args.output_dir, calibrated)
    print(json.dumps(report.to_dict(), indent=2, ensure_ascii=False))
    return 0 if report.passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
