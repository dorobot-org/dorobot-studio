"""Studio edge ONNX & Ascend 310B1/310P3 deployment bundle exporter (F-01 / P-01 bridge).

Exports Studio / LeRobot policy & VLM checkpoints across all 6 P-01 / F-01.4 families:
- ACT (`act`)
- SmolVLA (`smolvla`, eager attention + static SigLIP pos_ids + opset-14 bool guards)
- Diffusion Policy (`diffusion`, explicit deterministic `noise` input, auto `diffusers` overlay)
- VQ-BET (`vqbet`, deterministic greedy ArgMax replacing stochastic `torch.multinomial`)
- HIL-SERL Actor (`gaussian_actor`, deterministic `action_mean` head)
- Multimodal VLM Vision Tower (`smolvlm`, SigLIP ViT + Connector for F-01.4 Route B)

Produces per model:
- Static multi-input ONNX (`opset=14`, `dynamo=False`)
- PyTorch <-> ONNXRuntime CPU parity report (`max_abs_err`, `rmse`, `passed`)
- Dual-board Huawei CANN `atc` conversion script (`Ascend310B1` & `Ascend310P3`, LF + `SCRIPT_DIR`)
- DoRobot-compatible `RobotProfile` + `ModelManifest` JSON pair with SHA-256 locks

If `onnx`, `onnxruntime`, or `diffusers` is absent in the active Python environment,
the helper automatically re-execs via `uv run` with the active venv's `site-packages`
on `PYTHONPATH` without mutating the Studio venv.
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


def _load_checkpoint_stats(ckpt: Path) -> dict[str, Any] | None:
    """Load dataset stats from dataset-stats.json or LeRobot v0.6+ normalizer safetensors."""
    stats_path = ckpt / "dataset-stats.json"
    if stats_path.is_file():
        return json.loads(stats_path.read_text(encoding="utf-8"))
    try:
        from safetensors.torch import load_file
    except ImportError:
        return None
    extracted: dict[str, dict[str, list[float]]] = {}
    for st_file in sorted(ckpt.glob("policy_*processor_step_*normalizer_processor.safetensors")):
        tensors = load_file(str(st_file))
        for full_key, tensor in sorted(tensors.items()):
            for feat in ("observation.state", "action"):
                marker = f"{feat}."
                if full_key.startswith(marker):
                    stat_name = full_key[len(marker) :]
                elif f".buffer.{marker}" in full_key:
                    stat_name = full_key.split(f".buffer.{marker}", 1)[1]
                else:
                    continue
                if stat_name in ("mean", "std", "min", "max", "q01", "q99"):
                    extracted.setdefault(feat, {})[stat_name] = [
                        float(x) for x in tensor.detach().cpu().reshape(-1).tolist()
                    ]
    return extracted or None


def _derive_profile_and_bindings(
    ckpt: Path,
    cfg_json: dict[str, Any],
    contract: dict[str, Any] | None,
    dataset_stats: dict[str, Any] | None = None,
) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    policy_type = str(cfg_json.get("type", "act")).lower()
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
        cameras = cameras[: len(visual_keys)] if visual_keys else cameras
        action_names = list(rc.get("action_names") or [])
        action_units = list(rc.get("action_units") or ["rad"] * len(action_names))
        robot_type = str(rc.get("profile_id", "g1_23dof")).replace("-", "_")
        ctrl_lookup = {
            str(c["name"]): (float(c["lower"]), float(c["upper"]))
            for c in mc.get("controller", [])
        }
        grip_lo, grip_hi = mc.get("aperture", {}).get("width_bounds_m", [0.0, 0.080045])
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
                deltas.append(0.09)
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
        act_stats = (dataset_stats or {}).get("action") or {}
        if "min" in act_stats and "max" in act_stats and len(act_stats["min"]) >= action_dim:
            lowers = [round(float(lo) - max(0.25, abs(float(hi) - float(lo)) * 0.2), 6)
                      for lo, hi in zip(act_stats["min"][:action_dim], act_stats["max"][:action_dim], strict=True)]
            uppers = [round(float(hi) + max(0.25, abs(float(hi) - float(lo)) * 0.2), 6)
                      for lo, hi in zip(act_stats["min"][:action_dim], act_stats["max"][:action_dim], strict=True)]
            deltas = [round(max(0.25, abs(hi - lo) * 0.15), 6) for lo, hi in zip(lowers, uppers, strict=True)]
        elif "mean" in act_stats and "std" in act_stats and len(act_stats["mean"]) >= action_dim:
            lowers = [round(float(m) - max(1.0, 6.0 * float(s)), 6)
                      for m, s in zip(act_stats["mean"][:action_dim], act_stats["std"][:action_dim], strict=True)]
            uppers = [round(float(m) + max(1.0, 6.0 * float(s)), 6)
                      for m, s in zip(act_stats["mean"][:action_dim], act_stats["std"][:action_dim], strict=True)]
            deltas = [round(max(0.25, 2.0 * float(s)), 6) for s in act_stats["std"][:action_dim]]
        else:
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

    if policy_type == "diffusion":
        chunk_size = int(cfg_json.get("horizon", cfg_json.get("chunk_size", 16)))
    elif policy_type == "vqbet":
        chunk_size = int(cfg_json.get("action_chunk_size", cfg_json.get("chunk_size", 5)))
    elif policy_type == "gaussian_actor":
        chunk_size = 1
    else:
        chunk_size = int(cfg_json.get("chunk_size", 1))

    io_bindings: list[dict[str, Any]] = []
    for idx, feat_name in enumerate(visual_keys):
        cam = cameras[idx] if idx < len(cameras) else f"cam{idx + 1}"
        shape = [1, *[int(d) for d in input_features[feat_name]["shape"]]]
        io_bindings.append({"name": feat_name, "source": f"camera:{cam}", "shape": shape, "dtype": "float32"})
    if state_key:
        shape = [1, *[int(d) for d in input_features[state_key]["shape"]]]
        io_bindings.append({"name": state_key, "source": "robot_state", "shape": shape, "dtype": "float32"})
    if policy_type == "diffusion":
        io_bindings.append(
            {"name": "noise", "source": "noise", "shape": [1, chunk_size, len(action_names)], "dtype": "float32"}
        )
    elif policy_type == "smolvla":
        max_action_dim = int(cfg_json.get("max_action_dim", 32))
        io_bindings.append(
            {"name": "noise", "source": "noise", "shape": [1, chunk_size, max_action_dim], "dtype": "float32"}
        )
    io_bindings.append(
        {
            "name": "action",
            "source": "action",
            "shape": [1, chunk_size, len(action_names)],
            "dtype": "float32",
        }
    )
    return profile_dict, io_bindings


def _write_atc_script(
    out_root: Path,
    resolved_model_id: str,
    onnx_name: str,
    io_bindings: list[dict[str, Any]],
    soc_versions: tuple[str, ...],
) -> tuple[Path, dict[str, str]]:
    atc_commands: dict[str, str] = {}
    atc_lines = [
        "#!/usr/bin/env bash",
        "set -euo pipefail",
        'SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"',
        "",
    ]
    for soc in soc_versions:
        rel_onnx = f'"${{SCRIPT_DIR}}/{onnx_name}"'
        rel_out = f'"${{SCRIPT_DIR}}/{resolved_model_id}_{soc.lower()}"'
        cmd = build_atc_command(rel_onnx, rel_out, soc, io_bindings)
        atc_commands[soc] = cmd
        atc_lines.extend([f"# Target SoC: {soc}", cmd, ""])
    atc_script_path = out_root / f"{resolved_model_id}_atc_convert.sh"
    atc_script_path.write_text("\n".join(atc_lines), encoding="utf-8", newline="\n")
    if os.name != "nt":
        os.chmod(atc_script_path, 0o755)
    return atc_script_path, atc_commands


def _export_smolvlm_vision_in_process(
    ckpt: Path,
    out_root: Path,
    *,
    resolved_model_id: str,
    opset: int,
    soc_versions: tuple[str, ...],
    atol: float,
) -> dict[str, Any]:
    """Export SmolVLM2 SigLIP Vision Encoder + Connector (F-01.4 Route B ViT-on-NPU)."""
    import onnxruntime as ort
    import torch
    from transformers import AutoModelForImageTextToText

    model = AutoModelForImageTextToText.from_pretrained(
        str(ckpt),
        local_files_only=True,
        dtype=torch.float32,
        _attn_implementation="eager",
    ).eval()
    vm = model.model.vision_model
    img_size = int(getattr(vm.config, "image_size", 512))

    class _StaticVisionWrapper(torch.nn.Module):
        def __init__(self, vlm_model: Any, image_size: int) -> None:
            super().__init__()
            self.vision_model = vlm_model.model.vision_model
            self.connector = vlm_model.model.connector
            emb = self.vision_model.embeddings
            grid = int(image_size) // int(self.vision_model.patch_size)
            bounds = torch.arange(
                1.0 / emb.num_patches_per_side,
                1.0,
                1.0 / emb.num_patches_per_side,
                dtype=torch.float32,
            )
            fh = torch.clamp(torch.arange(grid, dtype=torch.float32) * (1.0 / grid), max=1.0 - 1e-6)
            bh = torch.bucketize(fh, bounds, right=True)
            pos_ids = (bh[:, None] * emb.num_patches_per_side + bh[None, :]).reshape(1, -1).to(torch.int64)
            self.register_buffer("static_pos_ids", pos_ids)

        def forward(self, pixel_values: torch.Tensor) -> torch.Tensor:
            emb = self.vision_model.embeddings
            patch_embeds = emb.patch_embedding(pixel_values)
            hidden = patch_embeds.flatten(2).transpose(1, 2) + emb.position_embedding(self.static_pos_ids)
            enc_out = self.vision_model.encoder(inputs_embeds=hidden, attention_mask=None).last_hidden_state
            enc_out = self.vision_model.post_layernorm(enc_out)
            return self.connector(enc_out)

    wrapper = _StaticVisionWrapper(model, image_size=img_size).eval().float()
    rng = np.random.default_rng(2026)
    sample_np = rng.uniform(-1.0, 1.0, size=(1, 3, img_size, img_size)).astype(np.float32)
    sample_pt = torch.from_numpy(sample_np)

    onnx_path = out_root / f"{resolved_model_id}.onnx"
    export_kwargs: dict[str, Any] = {
        "input_names": ["pixel_values"],
        "output_names": ["vision_tokens"],
        "opset_version": int(opset),
        "do_constant_folding": True,
    }
    if "dynamo" in inspect.signature(torch.onnx.export).parameters:
        export_kwargs["dynamo"] = False
    with torch.no_grad():
        torch.onnx.export(wrapper, (sample_pt,), str(onnx_path), **export_kwargs)

    with torch.inference_mode():
        pt_arr = wrapper(sample_pt).detach().cpu().numpy().astype(np.float64)
    session = ort.InferenceSession(str(onnx_path), providers=["CPUExecutionProvider"])
    ort_arr = np.asarray(session.run(["vision_tokens"], {"pixel_values": sample_np})[0], dtype=np.float64)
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
    io_bindings = [
        {"name": "pixel_values", "source": "camera:head", "shape": [1, 3, img_size, img_size], "dtype": "float32"},
        {"name": "vision_tokens", "source": "action", "shape": list(pt_arr.shape), "dtype": "float32"},
    ]
    atc_script_path, atc_commands = _write_atc_script(
        out_root, resolved_model_id, onnx_path.name, io_bindings, soc_versions
    )
    profile_dict = {
        "robot_type": "agibot_a3_vlm_nav",
        "description": "VLM scene understanding + bounded velocity profile (F-01.4 Route B ViT-on-NPU)",
        "profile_status": "sim_verified_hardware_unverified",
        "control_mode": "velocity",
        "control_topic": "agibot_a3/cmd_vel",
        "required_cameras": ["head"],
        "state_dim": 3,
        "action_dim": 3,
        "units": ["m/s", "m/s", "rad/s"],
        "joint_names": ["vx", "vy", "wz"],
        "action_lower": [-0.5, -0.3, -0.6],
        "action_upper": [0.8, 0.3, 0.6],
        "max_delta_per_step": [0.15, 0.1, 0.2],
        "state_action_indices": [0, 1, 2],
        "capability_scope": {
            "sim_capabilities": ["vlm_scene_understanding", "high_level_navigation"],
            "real_default_capabilities": ["vlm_scene_understanding", "high_level_navigation"],
            "downgrade_profile": None,
        },
    }
    profile_path = out_root / "agibot_a3_vlm_nav.profile.json"
    profile_path.write_text(json.dumps(profile_dict, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")

    manifest = {
        "manifest_status": "studio_pc_onnx_verified" if parity["passed"] else "studio_pc_onnx_failed",
        "model_id": resolved_model_id,
        "model_type": "vlm",
        "model_family": "vlm_vision_encoder",
        "model_version": "1.0.0",
        "runtime_backend": "openai_vlm",
        "board_runtime_backend": "ascend_vlm",
        "target_device": "cpu",
        "target_soc": soc_versions[0],
        "supported_socs": list(soc_versions),
        "quantization": "FP16",
        "weights_path": onnx_path.name,
        "weights_sha256": onnx_sha,
        "robot_profile": profile_path.name,
        "required_cameras": ["head"],
        "required_capabilities": ["vlm_scene_understanding"],
        "image_size": [img_size, img_size],
        "image_mean": [0.5, 0.5, 0.5],
        "image_std": [0.5, 0.5, 0.5],
        "resize_mode": "bilinear",
        "preprocess_owner": "node",
        "io_bindings": io_bindings,
        "require_robot_state": False,
        "action_chunk_size": 1,
        "n_action_steps": 1,
        "fps": 2.0,
        "max_input_age_ms": 2000.0,
        "max_camera_skew_ms": 50.0,
        "infer_timeout_ms": 5000.0,
        "enforce_delta_limit": True,
        "dependencies": {
            "python": "3.12",
            "onnx_opset": str(opset),
            "source_studio_checkpoint": str(ckpt),
            "vlm_route": "F-01.4 Route B: SigLIP ViT ONNX->Ascend .om + OpenAI HTTP LLM",
        },
    }
    manifest_path = out_root / f"{resolved_model_id}.onnx_manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")

    summary = {
        "schema": "dorobot.studio-edge-export.v1",
        "evidence_class": "PC_REAL",
        "model_id": resolved_model_id,
        "model_family": "vlm_vision_encoder",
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
    report_path.write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    return summary


def _resolve_smolvlm_source(
    vlm_name: str,
    *,
    default_vlm_repo: str = "HuggingFaceTB/SmolVLM2-500M-Video-Instruct",
) -> tuple[str, str | None]:
    """Return `(source, pinned_revision)` safely handling stale cross-machine local paths."""
    from prepare_vla import VLM_REV

    raw = str(vlm_name or "").strip()
    if raw and Path(raw).is_dir():
        return str(Path(raw).resolve()), None
    # Treat paths with drive letters, leading slashes/dots, backslashes, or >1 slash as stale local paths.
    looks_like_local = (
        not raw
        or "\\" in raw
        or ":" in raw
        or raw.startswith(("/", ".", "~"))
        or raw.count("/") != 1
    )
    if looks_like_local:
        return default_vlm_repo, VLM_REV
    if raw == default_vlm_repo:
        return raw, VLM_REV
    return raw, None


def _load_smolvla_tokenizer(
    vlm_name: str,
    *,
    default_vlm_repo: str = "HuggingFaceTB/SmolVLM2-500M-Video-Instruct",
) -> tuple[Any, str, str | None]:
    """Load SmolVLA tokenizer offline-first with pinned revision and unconditional token=False."""
    from prepare_vla import guard_non_official_hf_token, resolve_hf_endpoint
    from transformers import AutoTokenizer

    guard_non_official_hf_token(resolve_hf_endpoint())
    source, revision = _resolve_smolvlm_source(vlm_name, default_vlm_repo=default_vlm_repo)
    kwargs: dict[str, Any] = {"token": False}
    if revision is not None:
        kwargs["revision"] = revision
    try:
        tok = AutoTokenizer.from_pretrained(source, local_files_only=True, **kwargs)
    except (OSError, ValueError):
        tok = AutoTokenizer.from_pretrained(source, **kwargs)
    return tok, source, revision


def _export_in_process(
    checkpoint_dir: Path,
    out_dir: Path,
    *,
    model_id: str | None = None,
    opset: int = 14,
    soc_versions: tuple[str, ...] = SUPPORTED_SOCS,
    atol: float = 1e-3,
    prompt_text: str | None = None,
) -> dict[str, Any]:
    import onnxruntime as ort
    from prepare_vla import guard_non_official_hf_token, resolve_hf_endpoint

    guard_non_official_hf_token(resolve_hf_endpoint())

    ckpt = checkpoint_dir.resolve()
    out_root = out_dir.resolve()
    out_root.mkdir(parents=True, exist_ok=True)
    resolved_model_id = (model_id or ckpt.name).replace("-", "_")
    cfg_json = json.loads((ckpt / "config.json").read_text(encoding="utf-8"))

    # Multimodal VLM (SmolVLM2) SigLIP Vision Encoder + Connector path
    if str(cfg_json.get("model_type", "")).lower() == "smolvlm":
        return _export_smolvlm_vision_in_process(
            ckpt,
            out_root,
            resolved_model_id=resolved_model_id,
            opset=opset,
            soc_versions=soc_versions,
            atol=atol,
        )

    import torch
    from lerobot.policies.factory import get_policy_class

    try:
        from lerobot.configs.policies import PreTrainedConfig
    except ImportError:
        from lerobot.policies.pretrained import PreTrainedConfig  # type: ignore[no-redef]

    contract = None
    for cname in ("act-contract.json", "policy-contract.json", "g1-contract.json"):
        cpath = ckpt / cname
        if cpath.is_file():
            contract = json.loads(cpath.read_text(encoding="utf-8"))
            break
    dataset_stats = _load_checkpoint_stats(ckpt)

    profile_dict, io_bindings = _derive_profile_and_bindings(ckpt, cfg_json, contract, dataset_stats)
    profile_path = out_root / f"{profile_dict['robot_type']}.profile.json"
    profile_path.write_text(json.dumps(profile_dict, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")

    raw_type = str(cfg_json.get("type", "act")).lower()
    policy_cls = get_policy_class(raw_type)
    policy_cfg = PreTrainedConfig.from_pretrained(str(ckpt))
    policy_cfg.device = "cpu"
    if hasattr(policy_cfg, "pretrained_backbone_weights"):
        policy_cfg.pretrained_backbone_weights = None
    policy_type = str(policy_cfg.type).lower()
    if policy_type == "smolvla" and getattr(policy_cfg, "vlm_model_name", None):
        resolved_vlm_src, _ = _resolve_smolvlm_source(str(policy_cfg.vlm_model_name))
        policy_cfg.vlm_model_name = resolved_vlm_src
    policy = policy_cls.from_pretrained(str(ckpt), config=policy_cfg).to("cpu")
    policy.eval()

    input_bindings = [b for b in io_bindings if b["source"] != "action"]
    input_names = [str(b["name"]) for b in input_bindings]
    visual_keys = [str(b["name"]) for b in input_bindings if str(b["source"]).startswith("camera:")]
    action_dim = int(profile_dict["action_dim"])

    effective_atol = float(max(atol, 1e-2) if policy_type == "smolvla" else atol)
    baked_prompt_info: dict[str, Any] | None = None
    wrapper: torch.nn.Module

    if policy_type == "diffusion":

        class _StaticDiffusionWrapper(torch.nn.Module):
            def __init__(self, inner: Any, keys: list[str], img_keys: list[str]) -> None:
                super().__init__()
                self.inner = inner
                self.keys = keys
                self.img_keys = img_keys

            def forward(self, *tensors: Any) -> Any:
                raw = dict(zip(self.keys, tensors, strict=True))
                noise = raw.pop("noise")
                obs_batch: dict[str, Any] = {
                    "observation.state": raw["observation.state"].unsqueeze(1),
                    "observation.images": torch.stack([raw[k] for k in self.img_keys], dim=1).unsqueeze(1),
                }
                cond = self.inner.diffusion._prepare_global_conditioning(obs_batch)
                return self.inner.diffusion.conditional_sample(
                    batch_size=noise.shape[0],
                    global_cond=cond,
                    noise=noise,
                )

        wrapper = _StaticDiffusionWrapper(policy, input_names, visual_keys)
    elif policy_type == "vqbet":

        class _StaticVqBetWrapper(torch.nn.Module):
            def __init__(self, inner: Any, keys: list[str], img_keys: list[str]) -> None:
                super().__init__()
                self.inner = inner
                self.keys = keys
                self.img_keys = img_keys

            def forward(self, *tensors: Any) -> Any:
                raw = dict(zip(self.keys, tensors, strict=True))
                obs_batch: dict[str, Any] = {
                    "observation.state": raw["observation.state"].unsqueeze(1),
                    "observation.images": torch.stack([raw[k] for k in self.img_keys], dim=1).unsqueeze(1),
                }
                return self.inner.vqbet(obs_batch, rollout=True)

        wrapper = _StaticVqBetWrapper(policy, input_names, visual_keys)
    elif policy_type == "gaussian_actor":

        class _StaticGaussianActorWrapper(torch.nn.Module):
            def __init__(self, inner: Any, keys: list[str]) -> None:
                super().__init__()
                self.inner = inner
                self.keys = keys

            def forward(self, *tensors: Any) -> Any:
                obs = dict(zip(self.keys, tensors, strict=True))
                _, _, means = self.inner.actor(obs)
                return means.unsqueeze(1)

        wrapper = _StaticGaussianActorWrapper(policy, input_names)
    elif policy_type == "smolvla":
        policy = policy.float()
        vlm_model = policy.model.vlm_with_expert.get_vlm_model()
        vlm_model.vision_model.config._attn_implementation = "eager"
        if hasattr(vlm_model, "text_model"):
            vlm_model.text_model.config._attn_implementation = "eager"

        _vm = vlm_model.vision_model
        _emb = _vm.embeddings
        _img_h, _img_w = (
            (int(cfg_json["resize_imgs_with_padding"][0]), int(cfg_json["resize_imgs_with_padding"][1]))
            if cfg_json.get("resize_imgs_with_padding")
            else (int(_vm.config.image_size), int(_vm.config.image_size))
        )
        _hp = _img_h // int(_vm.patch_size)
        _wp = _img_w // int(_vm.patch_size)
        _bounds = torch.arange(
            1.0 / _emb.num_patches_per_side,
            1.0,
            1.0 / _emb.num_patches_per_side,
            dtype=torch.float32,
        )
        _fh = torch.clamp(torch.arange(_hp, dtype=torch.float32) * (1.0 / _hp), max=1.0 - 1e-6)
        _fw = torch.clamp(torch.arange(_wp, dtype=torch.float32) * (1.0 / _wp), max=1.0 - 1e-6)
        _bh = torch.bucketize(_fh, _bounds, right=True)
        _bw = torch.bucketize(_fw, _bounds, right=True)
        _static_pos_ids = (
            (_bh[:, None] * _emb.num_patches_per_side + _bw[None, :]).reshape(1, -1).to(torch.int64)
        )

        def _onnx_safe_embed_image(image: torch.Tensor) -> torch.Tensor:
            vm = vlm_model.vision_model
            emb = vm.embeddings
            patch_embeds = emb.patch_embedding(image.to(dtype=vm.dtype))
            pos_ids = _static_pos_ids.to(device=image.device).expand(image.shape[0], -1)
            hidden = patch_embeds.flatten(2).transpose(1, 2) + emb.position_embedding(pos_ids)
            enc_out = vm.encoder(inputs_embeds=hidden, attention_mask=None).last_hidden_state
            enc_out = vm.post_layernorm(enc_out)
            return vlm_model.connector(enc_out)

        policy.model.vlm_with_expert.embed_image = _onnx_safe_embed_image

        default_vlm_repo = "HuggingFaceTB/SmolVLM2-500M-Video-Instruct"
        vlm_name = str(cfg_json.get("vlm_model_name", default_vlm_repo))
        tok, tok_source, tok_revision = _load_smolvla_tokenizer(vlm_name, default_vlm_repo=default_vlm_repo)
        resolved_prompt = (
            prompt_text
            or ((contract or {}).get("task") or {}).get("instruction")
            or "Put the woodblock in the target zone."
        )
        baked_prompt_info = {
            "baked_prompt_text": resolved_prompt,
            "tokenizer_source": tok_source,
            "tokenizer_revision": tok_revision,
            "static_prompt_limitation": (
                "Static SmolVLA ONNX bakes tokenized prompt_text into constant graph buffers; "
                "re-export to change instruction."
            ),
        }
        txt = resolved_prompt if resolved_prompt.endswith("\n") else (resolved_prompt + "\n")
        encoded = tok(
            [txt],
            padding="max_length",
            truncation=True,
            max_length=int(cfg_json.get("tokenizer_max_length", 48)),
            return_tensors="pt",
        )
        max_state_dim = int(cfg_json.get("max_state_dim", 32))
        resize_hw = cfg_json.get("resize_imgs_with_padding")

        class _StaticSmolVLAWrapper(torch.nn.Module):
            def __init__(
                self,
                inner: Any,
                keys: list[str],
                img_keys: list[str],
                lang_tokens: torch.Tensor,
                lang_masks: torch.Tensor,
                state_pad_dim: int,
                act_dim: int,
                resize_target: list[int] | None,
            ) -> None:
                super().__init__()
                self.inner = inner
                self.keys = keys
                self.img_keys = img_keys
                self.state_pad_dim = state_pad_dim
                self.act_dim = act_dim
                self.resize_target = tuple(int(x) for x in resize_target) if resize_target else None
                self.register_buffer("lang_tokens", lang_tokens.to(torch.long))
                self.register_buffer("lang_masks", lang_masks.to(torch.bool))

            def forward(self, *tensors: Any) -> Any:
                raw = dict(zip(self.keys, tensors, strict=True))
                noise = raw.pop("noise")
                images = []
                img_masks = []
                for ik in self.img_keys:
                    im = raw[ik]
                    if self.resize_target is not None and (
                        im.shape[2] != self.resize_target[1] or im.shape[3] != self.resize_target[0]
                    ):
                        tw, th = int(self.resize_target[0]), int(self.resize_target[1])
                        cur_h, cur_w = int(im.shape[2]), int(im.shape[3])
                        ratio = max(cur_w / tw, cur_h / th)
                        rh, rw = int(cur_h / ratio), int(cur_w / ratio)
                        im = torch.nn.functional.interpolate(
                            im, size=(rh, rw), mode="bilinear", align_corners=False
                        )
                        pad_h = max(0, th - rh)
                        pad_w = max(0, tw - rw)
                        if pad_h > 0 or pad_w > 0:
                            im = torch.nn.functional.pad(im, (pad_w, 0, pad_h, 0), value=0.0)
                    im = im * 2.0 - 1.0
                    images.append(im)
                    img_masks.append(torch.ones((im.shape[0],), dtype=torch.bool, device=im.device))
                st = raw["observation.state"]
                if st.shape[-1] < self.state_pad_dim:
                    pad = torch.zeros(
                        (st.shape[0], self.state_pad_dim - st.shape[-1]),
                        dtype=st.dtype,
                        device=st.device,
                    )
                    st = torch.cat([st, pad], dim=-1)
                actions = self.inner.model.sample_actions(
                    images,
                    img_masks,
                    self.lang_tokens,
                    self.lang_masks,
                    st,
                    noise=noise,
                )
                return actions[:, :, : self.act_dim]

        wrapper = _StaticSmolVLAWrapper(
            policy,
            input_names,
            visual_keys,
            encoded["input_ids"],
            encoded["attention_mask"],
            max_state_dim,
            action_dim,
            resize_hw,
        )
    else:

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

    def _run_export_and_parity() -> dict[str, Any]:
        wrapper.eval()
        torch.onnx.export(wrapper, tuple(dummy_tensors), str(onnx_path), **export_kwargs)
        wrapper.eval()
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
        return {
            "pt_shape": list(pt_arr.shape),
            "ort_shape": list(ort_arr.shape),
            "max_abs_err": round(max_abs, 8),
            "rmse": round(rmse, 8),
            "atol": effective_atol,
            "passed": bool(pt_arr.shape == ort_arr.shape and max_abs <= effective_atol),
        }

    if policy_type == "vqbet":
        _orig_multinomial = torch.multinomial

        def _det_multinomial(
            probs: torch.Tensor,
            num_samples: int = 1,
            replacement: bool = False,
            *,
            generator: Any = None,
            out: Any = None,
        ) -> torch.Tensor:
            if num_samples != 1:
                return _orig_multinomial(probs, num_samples, replacement, generator=generator, out=out)
            res = torch.argmax(probs, dim=-1, keepdim=True)
            if out is not None:
                out.copy_(res)
                return out
            return res

        torch.multinomial = _det_multinomial  # type: ignore[assignment]
        try:
            parity = _run_export_and_parity()
        finally:
            torch.multinomial = _orig_multinomial  # type: ignore[assignment]
    elif policy_type == "smolvla":
        import lerobot.policies.smolvla.modeling_smolvla as _smolvla_mod

        _orig_cumsum = torch.cumsum
        _orig_sum = torch.sum
        _orig_make_att = _smolvla_mod.make_att_2d_masks

        def _safe_cumsum(input_t: torch.Tensor, dim: int, *args: Any, **kwargs: Any) -> torch.Tensor:
            if input_t.dtype == torch.bool:
                input_t = input_t.to(torch.int64)
            return _orig_cumsum(input_t, dim, *args, **kwargs)

        def _safe_sum(input_t: torch.Tensor, *args: Any, **kwargs: Any) -> torch.Tensor:
            if input_t.dtype == torch.bool:
                input_t = input_t.to(torch.int64)
            return _orig_sum(input_t, *args, **kwargs)

        def _safe_make_att(pad_masks: torch.Tensor, att_masks: torch.Tensor) -> torch.Tensor:
            cumsum = _safe_cumsum(att_masks, dim=1)
            att_2d = cumsum[:, None, :] <= cumsum[:, :, None]
            pad_2d = pad_masks[:, None, :] & pad_masks[:, :, None]
            return att_2d & pad_2d

        torch.cumsum = _safe_cumsum  # type: ignore[assignment]
        torch.sum = _safe_sum  # type: ignore[assignment]
        _smolvla_mod.make_att_2d_masks = _safe_make_att
        try:
            parity = _run_export_and_parity()
        finally:
            torch.cumsum = _orig_cumsum  # type: ignore[assignment]
            torch.sum = _orig_sum  # type: ignore[assignment]
            _smolvla_mod.make_att_2d_masks = _orig_make_att
    else:
        parity = _run_export_and_parity()

    onnx_sha = sha256_file(onnx_path)
    cam_bindings = [b for b in input_bindings if str(b["source"]).startswith("camera:")]
    img_h, img_w = (int(cam_bindings[0]["shape"][2]), int(cam_bindings[0]["shape"][3])) if cam_bindings else (480, 640)
    atc_script_path, atc_commands = _write_atc_script(
        out_root, resolved_model_id, onnx_path.name, io_bindings, soc_versions
    )

    norm_map = cfg_json.get(
        "normalization_mapping",
        {"VISUAL": "MEAN_STD", "STATE": "MEAN_STD", "ACTION": "MEAN_STD"},
    )
    is_vis_identity = str(norm_map.get("VISUAL", "MEAN_STD")).upper() == "IDENTITY"
    family_name = "hil_serl" if policy_type == "gaussian_actor" else policy_type
    action_chunk_size = int(io_bindings[-1]["shape"][1])

    manifest = {
        "manifest_status": "studio_pc_onnx_verified" if parity["passed"] else "studio_pc_onnx_failed",
        "model_id": resolved_model_id,
        "model_type": "vla",
        "model_family": family_name,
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
        "image_mean": [0.0, 0.0, 0.0] if is_vis_identity else [0.485, 0.456, 0.406],
        "image_std": [1.0, 1.0, 1.0] if is_vis_identity else [0.229, 0.224, 0.225],
        "resize_mode": "bilinear",
        "preprocess_owner": "node",
        "normalization": norm_map,
        "io_bindings": io_bindings,
        "require_robot_state": True,
        "action_chunk_size": action_chunk_size,
        "n_action_steps": int(cfg_json.get("n_action_steps", action_chunk_size)),
        "fps": 10.0,
        "max_input_age_ms": 500.0,
        "max_camera_skew_ms": 50.0,
        "infer_timeout_ms": 30000.0 if policy_type == "smolvla" else 5000.0,
        "enforce_delta_limit": True,
        "dataset_stats": dataset_stats,
        "dependencies": {
            "python": "3.12",
            "dora-rs": "1.1.0",
            "onnx_opset": str(opset),
            "source_studio_checkpoint": str(ckpt),
            **(
                {
                    "baked_prompt_text": str(baked_prompt_info["baked_prompt_text"]),
                    "tokenizer_source": str(baked_prompt_info["tokenizer_source"]),
                    "tokenizer_revision": str(baked_prompt_info["tokenizer_revision"] or ""),
                    "static_prompt_limitation": str(baked_prompt_info["static_prompt_limitation"]),
                }
                if baked_prompt_info
                else {}
            ),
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
        "model_family": family_name,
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
        **({"baked_prompt": baked_prompt_info} if baked_prompt_info else {}),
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
    """Export a Studio LeRobot/VLM checkpoint to ONNX+ATC, using a uv overlay when onnx/ort/diffusers are absent."""
    ckpt = Path(checkpoint_dir).resolve()
    dest = Path(out_dir).resolve()
    cfg_path = ckpt / "config.json"
    if not cfg_path.is_file():
        raise ValueError(f"Edge ONNX export requires a model directory with config.json: {ckpt}")
    cfg_json = json.loads(cfg_path.read_text(encoding="utf-8"))
    needs_diffusers = str(cfg_json.get("type", "")).lower() == "diffusion"

    has_onnx = importlib.util.find_spec("onnx") is not None
    has_ort = importlib.util.find_spec("onnxruntime") is not None
    has_diffusers = (not needs_diffusers) or (importlib.util.find_spec("diffusers") is not None)
    if has_onnx and has_ort and has_diffusers:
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
    extra_with = ["--with", "diffusers"] if needs_diffusers else []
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
        *extra_with,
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
    parser = argparse.ArgumentParser(description="Export Studio ACT/LeRobot/VLM model to static ONNX + Ascend ATC bundle")
    parser.add_argument("checkpoint_dir", help="Path to Studio policy or VLM checkpoint directory")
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
