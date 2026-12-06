"""Studio edge ONNX & Ascend 310B1/310P3 deployment bundle exporter (F-01 / P-01 bridge).

Exports a Studio LeRobot ACT policy directory (e.g. `g1-woodblock-act4002`) into:
- Static multi-input ONNX (`opset=14`, `dynamo=False`)
- PyTorch <-> ONNXRuntime CPU parity report (`max_abs_err`, `rmse`, `passed`)
- Dual-board Huawei CANN `atc` conversion script (`Ascend310B1` & `Ascend310P3`)
- DoRobot-compatible `RobotProfile` + `ModelManifest` JSON pair with SHA-256 locks

If `onnx` or `onnxruntime` is not installed in the active Python environment,
the helper can automatically re-exec via `uv run` with the active venv's
`site-packages` on `PYTHONPATH` without mutating the Studio venv.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import inspect
import json
import os
import shutil
import subprocess
import sys
import sysconfig
from pathlib import Path
from typing import Any

import numpy as np

SUPPORTED_SOCS = ("Ascend310B1", "Ascend310P3")
ROOT = Path(__file__).resolve().parents[2]


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def build_atc_command(
    onnx_path: str | Path,
    output_prefix: str | Path,
    soc_version: str,
    io_bindings: list[dict[str, Any]],
    precision_mode: str = "allow_fp32_to_fp16",
) -> str:
    if soc_version not in SUPPORTED_SOCS:
        raise ValueError(f"Unsupported soc_version={soc_version!r}")
    shape_parts = []
    for binding in io_bindings:
        if binding["source"] == "action":
            continue
        dims = ",".join(str(int(d)) for d in binding["shape"])
        shape_parts.append(f"{binding['name']}:{dims}")
    input_shape_arg = ";".join(shape_parts)
    return (
        f"atc --framework=5 "
        f"--model={onnx_path} "
        f"--output={output_prefix} "
        f"--input_format=NCHW "
        f'--input_shape="{input_shape_arg}" '
        f"--precision_mode={precision_mode} "
        f"--soc_version={soc_version}"
    )


def _derive_profile_and_bindings(
    ckpt: Path,
    cfg_json: dict[str, Any],
    contract: dict[str, Any] | None,
) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    input_features = cfg_json.get("input_features", {})
    visual_keys = [k for k, v in input_features.items() if str(v.get("type", "")).upper() == "VISUAL"]
    state_key = "observation.state" if "observation.state" in input_features else None

    rc = None
    mc = {}
    if contract:
        if isinstance(contract.get("task"), dict) and isinstance(contract["task"].get("robot_contract"), dict):
            rc = contract["task"]["robot_contract"]
        elif isinstance(contract.get("robot"), dict):
            rc = contract["robot"]
        if isinstance(contract.get("model_contract"), dict):
            mc = contract["model_contract"]
        elif isinstance(contract.get("model"), dict):
            mc = contract["model"]

    if rc is not None:
        cameras = list(rc.get("camera_channels") or [f"cam{i + 1}" for i in range(len(visual_keys))])
        action_names = list(rc.get("action_names") or [])
        action_units = list(rc.get("action_units") or ["rad"] * len(action_names))
        robot_type = str(rc.get("profile_id", "g1_23dof")).replace("-", "_")
        ctrl_lookup = {
            str(c["name"]): (float(c["lower"]), float(c["upper"]))
            for c in mc.get("controller", [])
        }
        grip_lo, grip_hi = mc.get("aperture", {}).get("width_bounds_m", [0.0, 0.080045])
        # Include a small engineering regression margin matching Studio's policy-action
        # projection envelope (policy_actions.py) so sub-millimeter neural overshoot at
        # nominal joint stops (e.g. left_gripper=0.0802m vs 0.080045m) is not false-blocked,
        # while large out-of-bounds actions still trigger E_ACTION_OUT_OF_LIMIT.
        joint_margin_rad = 0.05
        grip_margin_m = 0.01
        lowers, uppers, deltas = [], [], []
        for name, unit in zip(action_names, action_units, strict=True):
            if name in ctrl_lookup:
                lo, hi = ctrl_lookup[name]
                lowers.append(round(lo - joint_margin_rad, 6))
                uppers.append(round(hi + joint_margin_rad, 6))
                deltas.append(0.30 if "wrist" in name else 0.25)
            elif "gripper" in name or unit == "m":
                lowers.append(round(float(grip_lo) - grip_margin_m, 6))
                uppers.append(round(float(grip_hi) + grip_margin_m, 6))
                deltas.append(0.03)
            else:
                lowers.append(-3.1416)
                uppers.append(3.1416)
                deltas.append(0.25)
    else:
        action_dim = int(cfg_json.get("output_features", {}).get("action", {}).get("shape", [12])[0])
        cameras = ["head", "left_wrist", "right_wrist"][: len(visual_keys)]
        action_names = [f"joint_{i}" for i in range(action_dim)]
        action_units = ["rad"] * action_dim
        robot_type = f"{ckpt.name.replace('-', '_')}_robot"
        lowers = [-3.1416] * action_dim
        uppers = [3.1416] * action_dim
        deltas = [0.25] * action_dim

    profile_dict: dict[str, Any] = {
        "robot_type": robot_type,
        "description": f"Exported from Studio policy {ckpt.name}",
        "profile_status": "sim_verified_hardware_unverified",
        "control_mode": "joint_position",
        "control_topic": "g1/arm_commands",
        "required_cameras": cameras,
        "state_dim": len(action_names),
        "action_dim": len(action_names),
        "units": action_units,
        "joint_names": action_names,
        "action_lower": lowers,
        "action_upper": uppers,
        "max_delta_per_step": deltas,
        "state_action_indices": list(range(len(action_names))),
        "capability_scope": {
            "sim_capabilities": ["bimanual_manipulation", "vlm_scene_understanding", "high_level_navigation"],
            "real_default_capabilities": ["vlm_scene_understanding", "high_level_navigation"],
            "downgrade_profile": None,
            "downgrade_notes": "Exported from Studio simulation package; verify real robot SDK permissions before actuation.",
        },
    }

    io_bindings: list[dict[str, Any]] = []
    for idx, feat_name in enumerate(visual_keys):
        cam = cameras[idx] if idx < len(cameras) else f"cam{idx + 1}"
        shape = [1, *[int(d) for d in input_features[feat_name]["shape"]]]
        io_bindings.append({"name": feat_name, "source": f"camera:{cam}", "shape": shape, "dtype": "float32"})
    if state_key:
        shape = [1, *[int(d) for d in input_features[state_key]["shape"]]]
        io_bindings.append({"name": state_key, "source": "robot_state", "shape": shape, "dtype": "float32"})
    chunk_size = int(cfg_json.get("chunk_size", 1))
    io_bindings.append(
        {
            "name": "action",
            "source": "action",
            "shape": [1, chunk_size, len(action_names)],
            "dtype": "float32",
        }
    )
    return profile_dict, io_bindings


def _export_in_process(
    checkpoint_dir: Path,
    out_dir: Path,
    *,
    model_id: str | None = None,
    opset: int = 14,
    soc_versions: tuple[str, ...] = SUPPORTED_SOCS,
    atol: float = 1e-3,
) -> dict[str, Any]:
    import onnxruntime as ort
    if os.environ.get("DOROBOT_DISABLE_HF_MIRROR", "").strip().lower() not in {"1", "true", "yes"}:
        os.environ.setdefault("HF_ENDPOINT", "https://hf-mirror.com")

    import torch
    from lerobot.policies.factory import get_policy_class

    try:
        from lerobot.configs.policies import PreTrainedConfig
    except ImportError:
        from lerobot.policies.pretrained import PreTrainedConfig  # type: ignore[no-redef]

    ckpt = checkpoint_dir.resolve()
    out_root = out_dir.resolve()
    out_root.mkdir(parents=True, exist_ok=True)

    cfg_json = json.loads((ckpt / "config.json").read_text(encoding="utf-8"))
    contract_path = ckpt / "act-contract.json"
    contract = json.loads(contract_path.read_text(encoding="utf-8")) if contract_path.is_file() else None
    stats_path = ckpt / "dataset-stats.json"
    dataset_stats = json.loads(stats_path.read_text(encoding="utf-8")) if stats_path.is_file() else None

    profile_dict, io_bindings = _derive_profile_and_bindings(ckpt, cfg_json, contract)
    resolved_model_id = (model_id or ckpt.name).replace("-", "_")
    profile_path = out_root / f"{profile_dict['robot_type']}.profile.json"
    profile_path.write_text(json.dumps(profile_dict, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    policy_cfg = PreTrainedConfig.from_pretrained(str(ckpt))
    policy_cfg.device = "cpu"
    policy_cls = get_policy_class(policy_cfg.type)
    policy = policy_cls.from_pretrained(str(ckpt), config=policy_cfg).to("cpu")
    policy.eval()

    input_bindings = [b for b in io_bindings if b["source"] != "action"]
    input_names = [str(b["name"]) for b in input_bindings]

    class _StaticWrapper(torch.nn.Module):
        def __init__(self, inner: Any, keys: list[str]) -> None:
            super().__init__()
            self.inner = inner
            self.keys = keys

        def forward(self, *tensors: Any) -> Any:
            batch = dict(zip(self.keys, tensors, strict=True))
            if hasattr(self.inner, "predict_action_chunk"):
                return self.inner.predict_action_chunk(batch)
            return self.inner.select_action(batch)

    wrapper = _StaticWrapper(policy, input_names)
    rng = np.random.default_rng(2026)
    sample_inputs: dict[str, np.ndarray] = {}
    dummy_tensors = []
    for b in input_bindings:
        arr = rng.standard_normal(size=tuple(b["shape"])).astype(np.float32)
        sample_inputs[b["name"]] = arr
        dummy_tensors.append(torch.from_numpy(arr))

    onnx_path = out_root / f"{resolved_model_id}.onnx"
    export_kwargs: dict[str, Any] = {
        "input_names": input_names,
        "output_names": ["action"],
        "opset_version": int(opset),
        "do_constant_folding": True,
    }
    if "dynamo" in inspect.signature(torch.onnx.export).parameters:
        export_kwargs["dynamo"] = False
    torch.onnx.export(wrapper, tuple(dummy_tensors), str(onnx_path), **export_kwargs)

    with torch.inference_mode():
        pt_out = wrapper(*dummy_tensors)
    if isinstance(pt_out, tuple | list):
        pt_out = pt_out[0]
    pt_arr = pt_out.detach().cpu().numpy().astype(np.float64)

    session = ort.InferenceSession(str(onnx_path), providers=["CPUExecutionProvider"])
    ort_arr = np.asarray(session.run(["action"], sample_inputs)[0], dtype=np.float64)
    diff = np.abs(pt_arr - ort_arr)
    max_abs = float(np.max(diff))
    rmse = float(np.sqrt(np.mean(diff * diff)))
    parity = {
        "pt_shape": list(pt_arr.shape),
        "ort_shape": list(ort_arr.shape),
        "max_abs_err": round(max_abs, 8),
        "rmse": round(rmse, 8),
        "atol": float(atol),
        "passed": bool(pt_arr.shape == ort_arr.shape and max_abs <= atol),
    }

    onnx_sha = sha256_file(onnx_path)
    cam_bindings = [b for b in input_bindings if str(b["source"]).startswith("camera:")]
    img_h, img_w = (int(cam_bindings[0]["shape"][2]), int(cam_bindings[0]["shape"][3])) if cam_bindings else (480, 640)

    atc_commands: dict[str, str] = {}
    atc_lines = [
        "#!/usr/bin/env bash",
        "set -euo pipefail",
        'SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"',
        "",
    ]
    for soc in soc_versions:
        rel_onnx = f'"${{SCRIPT_DIR}}/{onnx_path.name}"'
        rel_out = f'"${{SCRIPT_DIR}}/{resolved_model_id}_{soc.lower()}"'
        cmd = build_atc_command(rel_onnx, rel_out, soc, io_bindings)
        atc_commands[soc] = cmd
        atc_lines.extend([f"# Target SoC: {soc}", cmd, ""])
    atc_script_path = out_root / f"{resolved_model_id}_atc_convert.sh"
    atc_script_path.write_text("\n".join(atc_lines), encoding="utf-8", newline="\n")
    if os.name != "nt":
        os.chmod(atc_script_path, 0o755)

    manifest = {
        "manifest_status": "studio_pc_onnx_verified" if parity["passed"] else "studio_pc_onnx_failed",
        "model_id": resolved_model_id,
        "model_type": "vla",
        "model_family": str(cfg_json.get("type", "act")),
        "model_version": "1.0.0",
        "runtime_backend": "onnxruntime",
        "board_runtime_backend": "ascend_om_policy",
        "target_device": "cpu",
        "target_soc": soc_versions[0],
        "supported_socs": list(soc_versions),
        "quantization": "FP16",
        "weights_path": onnx_path.name,
        "weights_sha256": onnx_sha,
        "robot_profile": profile_path.name,
        "required_cameras": profile_dict["required_cameras"],
        "required_capabilities": ["bimanual_manipulation"],
        "image_size": [img_h, img_w],
        "image_mean": [0.485, 0.456, 0.406],
        "image_std": [0.229, 0.224, 0.225],
        "resize_mode": "bilinear",
        "preprocess_owner": "node",
        "normalization": cfg_json.get(
            "normalization_mapping",
            {"VISUAL": "MEAN_STD", "STATE": "MEAN_STD", "ACTION": "MEAN_STD"},
        ),
        "io_bindings": io_bindings,
        "require_robot_state": True,
        "action_chunk_size": int(cfg_json.get("chunk_size", 1)),
        "n_action_steps": int(cfg_json.get("n_action_steps", 1)),
        "fps": 10.0,
        "max_input_age_ms": 500.0,
        "max_camera_skew_ms": 50.0,
        "infer_timeout_ms": 5000.0,
        "enforce_delta_limit": True,
        "dataset_stats": dataset_stats,
        "dependencies": {
            "python": "3.12",
            "dora-rs": "1.1.0",
            "onnx_opset": str(opset),
            "source_studio_checkpoint": str(ckpt),
        },
    }
    manifest_path = out_root / f"{resolved_model_id}.onnx_manifest.json"
    manifest_path.write_text(
        json.dumps(manifest, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )

    summary = {
        "schema": "dorobot.studio-edge-export.v1",
        "evidence_class": "PC_REAL",
        "model_id": resolved_model_id,
        "source_checkpoint": str(ckpt),
        "onnx_path": str(onnx_path),
        "onnx_bytes": onnx_path.stat().st_size,
        "onnx_sha256": onnx_sha,
        "opset": int(opset),
        "profile_path": str(profile_path),
        "manifest_path": str(manifest_path),
        "atc_script_path": str(atc_script_path),
        "atc_commands": atc_commands,
        "parity": parity,
        "passed": bool(parity["passed"]),
        "what_is_not_proven": [
            "PC_REAL ONNX export & ONNXRuntime parity do NOT prove Ascend 310B1/310P3 NPU .om conversion or board FPS (WAIT_DEVICE)."
        ],
    }
    report_path = out_root / f"{resolved_model_id}.export_report.json"
    report_path.write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    return summary


def _find_uv_executable() -> str | None:
    """Locate `uv` across PATH and common macOS/Linux/mise user install directories."""
    found = shutil.which("uv")
    if found:
        return found
    home = Path.home()
    candidates = [
        home / ".local" / "bin" / "uv",
        home / ".cargo" / "bin" / "uv",
        Path("/opt/homebrew/bin/uv"),
        Path("/usr/local/bin/uv"),
    ]
    mise_root = home / ".local" / "share" / "mise" / "installs" / "uv"
    if mise_root.is_dir():
        for match in sorted(mise_root.rglob("uv"), reverse=True):
            if match.is_file() and os.access(match, os.X_OK):
                candidates.append(match)
    for cand in candidates:
        if cand.is_file():
            return str(cand)
    return None


def export_studio_policy_to_edge_onnx(
    checkpoint_dir: str | Path,
    out_dir: str | Path,
    *,
    model_id: str | None = None,
    opset: int = 14,
    soc_versions: tuple[str, ...] = SUPPORTED_SOCS,
    atol: float = 1e-3,
) -> dict[str, Any]:
    """Export a Studio LeRobot checkpoint to ONNX+ATC, using a uv overlay when onnx/ort are absent."""
    ckpt = Path(checkpoint_dir).resolve()
    dest = Path(out_dir).resolve()
    if not (ckpt / "config.json").is_file():
        raise ValueError(f"Edge ONNX export requires a LeRobot policy directory with config.json: {ckpt}")

    has_onnx = importlib.util.find_spec("onnx") is not None
    has_ort = importlib.util.find_spec("onnxruntime") is not None
    if has_onnx and has_ort:
        return _export_in_process(
            ckpt, dest, model_id=model_id, opset=opset, soc_versions=soc_versions, atol=atol
        )

    uv = _find_uv_executable()
    if not uv:
        raise RuntimeError(
            "Edge ONNX export requires onnx and onnxruntime (or `uv` available on PATH for isolated overlay)"
        )
    env = os.environ.copy()
    paths_map = sysconfig.get_paths()
    site_dirs: list[str] = []
    for key in ("platlib", "purelib"):
        val = paths_map.get(key, "")
        if val and val not in site_dirs:
            site_dirs.append(val)
    existing_pp = env.get("PYTHONPATH", "")
    if existing_pp:
        site_dirs.append(existing_pp)
    env["PYTHONPATH"] = os.pathsep.join(site_dirs)
    py_ver = f"{sys.version_info.major}.{sys.version_info.minor}"
    soc_arg = "both" if len(soc_versions) > 1 else soc_versions[0]
    cmd = [
        uv,
        "run",
        "--no-project",
        "--python",
        py_ver,
        "--with",
        "onnx",
        "--with",
        "onnxruntime",
        "--with",
        "numpy>=2.0.0,<2.3.0",
        "python",
        str(Path(__file__).resolve()),
        str(ckpt),
        "--out-dir",
        str(dest),
        "--opset",
        str(opset),
        "--soc-version",
        soc_arg,
        "--atol",
        str(atol),
    ]
    if model_id:
        cmd.extend(["--model-id", model_id])
    proc = subprocess.run(cmd, env=env, capture_output=True, text=True, check=False, timeout=600)
    if proc.returncode != 0:
        raise RuntimeError(f"Edge ONNX export subprocess failed (rc={proc.returncode}): {proc.stderr[-1200:]}")
    resolved_model_id = (model_id or ckpt.name).replace("-", "_")
    report_path = dest / f"{resolved_model_id}.export_report.json"
    return json.loads(report_path.read_text(encoding="utf-8"))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Export Studio ACT/LeRobot policy to static ONNX + Ascend ATC bundle")
    parser.add_argument("checkpoint_dir", help="Path to Studio policy checkpoint directory")
    parser.add_argument("--out-dir", required=True, help="Output directory for ONNX, manifest & ATC script")
    parser.add_argument("--model-id", default=None)
    parser.add_argument("--opset", type=int, default=14)
    parser.add_argument("--soc-version", choices=("Ascend310B1", "Ascend310P3", "both"), default="both")
    parser.add_argument("--atol", type=float, default=1e-3)
    args = parser.parse_args(argv)

    socs = SUPPORTED_SOCS if args.soc_version == "both" else (args.soc_version,)
    summary = export_studio_policy_to_edge_onnx(
        args.checkpoint_dir,
        args.out_dir,
        model_id=args.model_id,
        opset=args.opset,
        soc_versions=socs,
        atol=args.atol,
    )
    print(json.dumps(summary, indent=2, ensure_ascii=False))
    return 0 if summary.get("passed") else 1


if __name__ == "__main__":
    raise SystemExit(main())
