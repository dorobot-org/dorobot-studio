"""Multi-policy LeRobot 0.6.0 Studio trainer & inference adapter.

Adds native Studio training and live Nexus simulation evaluation support for:
  - Diffusion Policy (`diffusion`) — ResNet18 + 1D UNet + DDIM action-chunking
  - VQ-BET (`vqbet`) — ResNet18 + 2-stage RVQ-VAE + minGPT action-chunking
  - HIL-SERL Actor (`hil_serl`) — LeRobot GaussianActorPolicy deterministic actor

Every checkpoint writes a complete immutable Studio package (`policy-contract.json`,
`config.json`, `model.safetensors`, `dataset-stats.json`, `trainer.pt`,
`training-summary.json`) directly loadable by `studio_models.py`, testable inside
Studio's 3D G1 Nexus viewport (`GraspEvaluator`), and exportable to static ONNX +
Ascend 310B1/310P3 ATC via `studio_edge_export.py`.
"""

from __future__ import annotations

import copy
import hashlib
import json
import math
import os
import random
import sys
import time
from pathlib import Path
from typing import Any

import numpy as np

from act_baseline import (
    ProgressWriter,
    backbone_path,
    publish_directory,
    read_json,
    safe_file,
    torch_setup,
    write_json,
)

POLICY_SCHEMA = "dorobot.studio-policy.v1"
MULTI_POLICY_PROVIDERS = ("diffusion", "vqbet", "hil_serl")
DEFAULT_IMAGE_HW = (128, 128)
IMAGENET_MEAN = np.array([0.485, 0.456, 0.406], dtype=np.float32).reshape(3, 1, 1)
IMAGENET_STD = np.array([0.229, 0.224, 0.225], dtype=np.float32).reshape(3, 1, 1)


def default_parameters_for_provider(provider: str) -> dict[str, Any]:
    """Sensible default Studio recipes per policy family."""
    p = provider.lower()
    if p == "diffusion":
        return {
            "steps": 3000,
            "batch_size": 16,
            "microbatch_size": 16,
            "chunk_size": 16,
            "n_action_steps": 10,
            "learning_rate": 3e-4,
            "weight_decay": 1e-5,
            "image_size": 128,
            "num_inference_steps": 10,
        }
    if p == "vqbet":
        return {
            "steps": 2000,
            "batch_size": 16,
            "microbatch_size": 16,
            "chunk_size": 10,
            "n_action_steps": 10,
            "learning_rate": 3e-4,
            "weight_decay": 1e-5,
            "image_size": 128,
        }
    if p == "hil_serl":
        return {
            "steps": 6000,
            "batch_size": 32,
            "microbatch_size": 32,
            "chunk_size": 1,
            "n_action_steps": 1,
            "learning_rate": 3e-4,
            "weight_decay": 1e-4,
            "image_size": 128,
        }
    raise ValueError(f"Unsupported multi-policy provider: {provider!r}")


def validate_multi_parameters(provider: str, parameters: dict[str, Any]) -> dict[str, Any]:
    """Validate training parameters for diffusion / vqbet / hil_serl."""
    p = provider.lower()
    if p not in MULTI_POLICY_PROVIDERS:
        raise ValueError(f"Unsupported multi-policy provider: {provider!r}")
    defaults = default_parameters_for_provider(p)
    value = dict(parameters)
    value["provider"] = p

    # Preserve ACT defaults if passed unchanged by UI, or apply provider defaults
    for key, dval in defaults.items():
        if key not in value or value[key] is None:
            value[key] = dval

    # UI passes ACT default chunk/steps if user did not edit recipe; clamp valid bounds
    if p == "diffusion":
        # Diffusion UNet with 3 down_dims requires horizon divisible by 4 (and >= 8)
        h = int(value["chunk_size"])
        if h < 8 or h % 4 != 0:
            h = max(8, ((h + 3) // 4) * 4)
        value["chunk_size"] = h
        value["n_action_steps"] = max(1, min(int(value["n_action_steps"]), h))
    elif p == "vqbet":
        h = max(2, min(int(value["chunk_size"]), 32))
        value["chunk_size"] = h
        value["n_action_steps"] = max(1, min(int(value["n_action_steps"]), h))
    elif p == "hil_serl":
        value["chunk_size"] = 1
        value["n_action_steps"] = 1

    for name, default, lo, hi in (
        ("steps", defaults["steps"], 1, 1_000_000),
        ("threads", 4, 1, 256),
        ("seed", 42, 0, 2**32 - 1),
        ("batch_size", defaults["batch_size"], 1, 256),
        ("image_size", defaults["image_size"], 64, 480),
    ):
        num = value.setdefault(name, default)
        if type(num) is not int or not lo <= num <= hi:
            raise ValueError(f"{name} must be an integer in {lo}..{hi}")

    for name, default, lo, hi in (
        ("learning_rate", defaults["learning_rate"], 0.0, 1.0),
        ("weight_decay", defaults["weight_decay"], -1e-12, 1.0),
    ):
        num = value.setdefault(name, default)
        if type(num) not in (int, float) or not math.isfinite(num) or not lo < num <= hi:
            if not (name == "weight_decay" and num == 0):
                raise ValueError(f"Invalid {name}: {num}")

    if type(value.setdefault("random_backbone", False)) is not bool:
        raise ValueError("random_backbone must be boolean")
    return value


def _compute_stats(states: np.ndarray, actions: np.ndarray, cam_count: int, *, pad_minmax: float = 0.0) -> dict[str, Any]:
    def _vec(arr: np.ndarray, pad: float) -> dict[str, list[float]]:
        lo = arr.min(axis=0).astype(np.float64)
        hi = arr.max(axis=0).astype(np.float64)
        if pad > 0.0:
            span = np.maximum(hi - lo, 1e-3)
            lo = lo - pad * span
            hi = hi + pad * span
        return {
            "mean": arr.mean(axis=0).astype(float).tolist(),
            "std": np.maximum(arr.std(axis=0), 1e-3).astype(float).tolist(),
            "min": lo.astype(float).tolist(),
            "max": hi.astype(float).tolist(),
        }

    stats: dict[str, Any] = {
        "observation.state": _vec(states, 0.0),
        "action": _vec(actions, pad_minmax),
    }
    for i in range(cam_count):
        stats[f"observation.images.camera{i + 1}"] = {
            "mean": [0.485, 0.456, 0.406],
            "std": [0.229, 0.224, 0.225],
        }
    return stats


def _norm_mean_std(x: np.ndarray, st: dict[str, list[float]]) -> np.ndarray:
    m = np.asarray(st["mean"], dtype=np.float32)
    s = np.asarray(st["std"], dtype=np.float32)
    return (x - m) / s


def _denorm_mean_std(x: np.ndarray, st: dict[str, list[float]]) -> np.ndarray:
    m = np.asarray(st["mean"], dtype=np.float32)
    s = np.asarray(st["std"], dtype=np.float32)
    return x * s + m


def _norm_min_max(x: np.ndarray, st: dict[str, list[float]]) -> np.ndarray:
    lo = np.asarray(st["min"], dtype=np.float32)
    hi = np.asarray(st["max"], dtype=np.float32)
    span = np.where((hi - lo) > 1e-6, hi - lo, 1.0)
    return 2.0 * (x - lo) / span - 1.0


def _denorm_min_max(x: np.ndarray, st: dict[str, list[float]]) -> np.ndarray:
    lo = np.asarray(st["min"], dtype=np.float32)
    hi = np.asarray(st["max"], dtype=np.float32)
    span = np.where((hi - lo) > 1e-6, hi - lo, 1.0)
    return 0.5 * (x + 1.0) * span + lo


def _resize_bilinear_hw(arr: np.ndarray, target_h: int, target_w: int) -> np.ndarray:
    """Half-pixel bilinear resize matching `dorobot.model_runtime.BaseModelNode` 1:1."""
    h, w = arr.shape[:2]
    if h == target_h and w == target_w:
        return arr.astype(np.float32)
    y_coords = np.clip((np.arange(target_h, dtype=np.float32) + 0.5) * (h / float(target_h)) - 0.5, 0.0, max(h - 1, 0))
    x_coords = np.clip((np.arange(target_w, dtype=np.float32) + 0.5) * (w / float(target_w)) - 0.5, 0.0, max(w - 1, 0))
    y0 = np.floor(y_coords).astype(np.int32)
    x0 = np.floor(x_coords).astype(np.int32)
    y1 = np.minimum(y0 + 1, h - 1)
    x1 = np.minimum(x0 + 1, w - 1)
    wy = (y_coords - y0)[:, None, None]
    wx = (x_coords - x0)[None, :, None]
    img = arr.astype(np.float32)
    top = img[y0][:, x0] * (np.float32(1.0) - wx) + img[y0][:, x1] * wx
    bottom = img[y1][:, x0] * (np.float32(1.0) - wx) + img[y1][:, x1] * wx
    return (top * (np.float32(1.0) - wy) + bottom * wy).astype(np.float32)


def _preload_train_episodes(
    dataset: Any,
    camera_names: list[str],
    image_hw: tuple[int, int],
    cancelled: Any = None,
) -> list[dict[str, Any]]:
    """Preload & resize train split RGB frames into RAM for fast GPU training."""
    from PIL import Image

    episodes: list[dict[str, Any]] = []
    h, w = image_hw
    for eid in dataset.splits["train"]:
        if cancelled and cancelled():
            raise InterruptedError("Training cancelled while caching dataset frames")
        frames = dataset.frames[eid]
        directory = dataset.root / "workbench-data/episodes" / eid
        states = np.asarray([f["observation"] for f in frames], dtype=np.float32)
        actions = np.asarray(dataset.labels[eid], dtype=np.float32)
        imgs: dict[str, list[np.ndarray]] = {c: [] for c in camera_names}
        for frame in frames:
            src_idx = frame["_source_frame_index"]
            for c in camera_names:
                with Image.open(safe_file(directory, f"{src_idx:06d}-{c}.png")) as im:
                    rgb_arr = np.asarray(im.convert("RGB"), dtype=np.uint8)
                    if rgb_arr.shape[0] != h or rgb_arr.shape[1] != w:
                        rgb_arr = np.clip(np.rint(_resize_bilinear_hw(rgb_arr, h, w)), 0, 255).astype(np.uint8)
                    imgs[c].append(rgb_arr.transpose(2, 0, 1))
        episodes.append(
            {
                "id": eid,
                "states": states,
                "actions": actions,
                "images": {c: np.stack(imgs[c], axis=0) for c in camera_names},
            }
        )
    return episodes


def _prune_stationary_dwell_frames(episodes: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Remove stationary timer-dwell frames for 1-step Markovian actors (HIL-SERL).

    Demonstration trajectories contain ~1s stationary dwell pauses after clamping and
    after lowering before gripper release. Keeping only active motion, gripper
    transition frames, and terminal hold frames removes static-state label ambiguity
    so a single-step reactive actor cleanly progresses through lift -> place -> release.
    """
    pruned: list[dict[str, Any]] = []
    for ep in episodes:
        st = ep["states"]
        ac = ep["actions"]
        n = len(st)
        keep: list[int] = []
        for i in range(n):
            if i >= n - 3:
                keep.append(i)
                continue
            ds_next = float(np.max(np.abs(st[i + 1] - st[i])))
            grip_flip = i > 0 and abs(float(ac[i, 10]) - float(ac[i - 1, 10])) > 0.02
            grip_opening = float(ac[i, 10]) > 0.05 and float(st[i, 10]) < 0.068
            if ds_next > 0.0025 or grip_flip or grip_opening:
                keep.append(i)
        if len(keep) < 8:
            pruned.append(ep)
            continue
        idx = np.asarray(keep, dtype=np.int64)
        pruned.append(
            {
                "id": ep["id"],
                "states": st[idx],
                "actions": ac[idx],
                "images": {c: arr[idx] for c, arr in ep["images"].items()},
            }
        )
    return pruned


def _collect_hil_serl_intervention_episodes(
    dataset: Any,
    policy: Any,
    stats: dict[str, Any],
    used_cameras: list[str],
    image_hw: tuple[int, int],
    device: str,
    torch_mod: Any,
    *,
    anchors: tuple[int, ...] = (0, 2, 4),
    arm_intervention_rad: float = 0.05,
    grip_intervention_m: float = 0.02,
    round_idx: int = 1,
) -> list[dict[str, Any]]:
    """True HIL-SERL online intervention rollout (Luo et al. 2024):
    rolls out the current GaussianActorPolicy live in the bundle's 3D G1 Nexus sim,
    letting the policy drive within the safe corridor while the deterministic GraspTeacher
    intervenes whenever the actor drifts beyond tolerance, appending exact on-policy
    recovery transitions (s_t, I_t, a*_t) to the HIL-SERL replay buffer.
    """
    from environment_catalog import load_environment
    from grasp_task import GraspTeacher, setup_episode
    from policy_actions import project_policy_action
    from robot_contracts import model_for_profile
    from simulation import Simulation

    spec = dataset.spec
    task = spec["task"]
    h, w = image_hw
    collected: list[dict[str, Any]] = []
    policy.eval()

    sim = Simulation(
        observation_profile=spec["observation_profile"]["id"],
        environment=load_environment(spec["environment_contract"]["id"]),
        robot_model=model_for_profile(spec["robot_contract"]["profile_id"]),
    )
    try:
        for anc in anchors:
            ctx = setup_episode(sim, task, seed=42, index=anc)
            teacher = GraspTeacher(sim, task, ctx)
            st_list: list[np.ndarray] = []
            ac_list: list[np.ndarray] = []
            im_lists: dict[str, list[np.ndarray]] = {c: [] for c in used_cameras}
            for _step in range(145):
                obs_np = np.asarray(sim.observation(), dtype=np.float32)
                raw_imgs = {c: sim.render(c) for c in used_cameras}

                # Query current GaussianActorPolicy
                st_norm = _norm_min_max(obs_np, stats["observation.state"])
                obs_t: dict[str, Any] = {
                    "observation.state": torch_mod.from_numpy(st_norm[np.newaxis, :]).to(device),
                }
                resized_u8: dict[str, np.ndarray] = {}
                for ci, c in enumerate(used_cameras):
                    rgb = raw_imgs[c]
                    if rgb.shape[0] != h or rgb.shape[1] != w:
                        rf = _resize_bilinear_hw(rgb, h, w)
                        u8 = np.clip(np.rint(rf), 0, 255).astype(np.uint8)
                        arr = (rf * np.float32(1.0 / 255.0)).astype(np.float32)
                    else:
                        u8 = rgb.astype(np.uint8)
                        arr = (rgb.astype(np.float32) * np.float32(1.0 / 255.0)).astype(np.float32)
                    resized_u8[c] = u8.transpose(2, 0, 1)
                    arr = ((arr.transpose(2, 0, 1) - IMAGENET_MEAN) / IMAGENET_STD).astype(np.float32)
                    obs_t[f"observation.images.camera{ci + 1}"] = torch_mod.from_numpy(
                        np.ascontiguousarray(arr[np.newaxis, ...])
                    ).to(device)

                with torch_mod.inference_mode():
                    _, _, means = policy.actor(obs_t)
                    pol_act = _denorm_min_max(means[0].detach().cpu().numpy(), stats["action"]).astype(np.float32)

                # Supervisor computes exact corrective label for the actual visited state
                t_res = teacher.update()
                exp_act = np.asarray(sim._action_vector(sim.goal), dtype=np.float32)
                if t_res.get("done"):
                    break

                st_list.append(obs_np)
                ac_list.append(exp_act)
                for c in used_cameras:
                    im_lists[c].append(resized_u8[c])

                # Execute policy action if within corridor; otherwise keep supervisor intervention
                arm_err = float(np.max(np.abs(pol_act[:5] - exp_act[:5])))
                grip_err = abs(float(pol_act[10] - exp_act[10]))
                if arm_err < arm_intervention_rad and grip_err < grip_intervention_m:
                    proj = project_policy_action(pol_act, robot_model=sim.robot_model)
                    sim.apply_action(np.asarray(proj["action"]))

                for _ in range(5):
                    sim.step(0.02)
                    if teacher.evaluator.update(sim, valid_action=True).get("done"):
                        break
                if teacher.evaluator.last and teacher.evaluator.last.get("done"):
                    break

            if len(st_list) >= 10:
                collected.append(
                    {
                        "id": f"hil-serl-r{round_idx}-a{anc}",
                        "states": np.stack(st_list, axis=0),
                        "actions": np.stack(ac_list, axis=0),
                        "images": {c: np.stack(im_lists[c], axis=0) for c in used_cameras},
                    }
                )
    finally:
        sim.close()
    return _prune_stationary_dwell_frames(collected)


def _prepare_gpu_cache(
    episodes: list[dict[str, Any]],
    camera_names: list[str],
    stats: dict[str, Any],
    norm_mode: str,
    device: str,
    torch_mod: Any,
) -> dict[str, Any]:
    """Pack all train frames into contiguous device tensors for fast vectorized sampling."""
    norm_fn = _norm_mean_std if norm_mode == "MEAN_STD" else _norm_min_max
    all_st, all_ac = [], []
    all_imgs: list[list[np.ndarray]] = [[] for _ in camera_names]
    ep_starts: list[int] = []
    ep_lens: list[int] = []
    offset = 0
    for ep in episodes:
        n = len(ep["states"])
        ep_starts.append(offset)
        ep_lens.append(n)
        all_st.append(norm_fn(ep["states"], stats["observation.state"]))
        all_ac.append(norm_fn(ep["actions"], stats["action"]))
        for ci, c in enumerate(camera_names):
            all_imgs[ci].append(ep["images"][c])
        offset += n

    cat_st = torch_mod.from_numpy(np.concatenate(all_st, axis=0)).to(device=device, dtype=torch_mod.float32)
    cat_ac = torch_mod.from_numpy(np.concatenate(all_ac, axis=0)).to(device=device, dtype=torch_mod.float32)
    # Keep images as uint8 on device (~160 MB for 15 eps @ 128x128) and normalize per batch on GPU
    cat_imgs = [
        torch_mod.from_numpy(np.concatenate(imgs, axis=0)).to(device=device, dtype=torch_mod.uint8)
        for imgs in all_imgs
    ]
    mean_t = torch_mod.tensor([0.485, 0.456, 0.406], device=device, dtype=torch_mod.float32).view(1, 3, 1, 1)
    std_t = torch_mod.tensor([0.229, 0.224, 0.225], device=device, dtype=torch_mod.float32).view(1, 3, 1, 1)
    return {
        "states": cat_st,
        "actions": cat_ac,
        "images": cat_imgs,
        "ep_starts": np.asarray(ep_starts, dtype=np.int64),
        "ep_lens": np.asarray(ep_lens, dtype=np.int64),
        "mean": mean_t,
        "std": std_t,
        "device": device,
    }


def _sample_device_batch(
    cache: dict[str, Any],
    rng: np.random.Generator,
    *,
    batch_size: int,
    horizon: int,
    torch_mod: Any,
    photometric_jitter: bool = False,
) -> dict[str, Any]:
    device = cache["device"]
    n_eps = len(cache["ep_starts"])
    ep_ids = rng.integers(0, n_eps, size=batch_size)
    lens = cache["ep_lens"][ep_ids]
    starts = cache["ep_starts"][ep_ids]
    rel_idx = np.floor(rng.random(batch_size) * lens).astype(np.int64)
    abs_idx = starts + rel_idx

    offsets = np.arange(horizon, dtype=np.int64)[None, :]  # (1, H)
    raw_rel = rel_idx[:, None] + offsets  # (B, H)
    is_pad = raw_rel >= lens[:, None]
    clipped_abs = starts[:, None] + np.minimum(raw_rel, lens[:, None] - 1)

    abs_t = torch_mod.from_numpy(abs_idx).to(device=device, dtype=torch_mod.long)
    clip_t = torch_mod.from_numpy(clipped_abs).to(device=device, dtype=torch_mod.long)
    pad_t = torch_mod.from_numpy(is_pad).to(device=device, dtype=torch_mod.bool)

    batch: dict[str, Any] = {
        "observation.state": cache["states"][abs_t],
        "action": cache["actions"][clip_t],
        "action_is_pad": pad_t,
    }
    mean_t = cache["mean"]
    std_t = cache["std"]
    for ci, img_buf in enumerate(cache["images"]):
        im = img_buf[abs_t].float().mul_(1.0 / 255.0)
        if photometric_jitter:
            gain = torch_mod.empty((batch_size, 1, 1, 1), device=device).uniform_(0.95, 1.05)
            bias = torch_mod.empty((batch_size, 1, 1, 1), device=device).uniform_(-0.02, 0.02)
            im = (im * gain + bias).clamp_(0.0, 1.0)
        im = (im - mean_t) / std_t
        batch[f"observation.images.camera{ci + 1}"] = im
    return batch


def _configure_torch_backbone_cache(random_backbone: bool, seed: int) -> tuple[str | None, dict[str, Any]]:
    if random_backbone:
        return None, {
            "backbone": "random",
            "backbone_sha256": None,
            "seed": seed,
        }
    path = backbone_path()
    if path.is_file():
        # Ensure torchvision resolves the local pinned cache offline without re-downloading
        os.environ["TORCH_HOME"] = str(path.parents[1])
        with path.open("rb") as stream:
            sha = hashlib.file_digest(stream, "sha256").hexdigest()
        return "ResNet18_Weights.IMAGENET1K_V1", {
            "backbone": "ResNet18_Weights.IMAGENET1K_V1",
            "backbone_sha256": sha,
            "backbone_cache": str(path),
            "seed": seed,
        }
    return None, {
        "backbone": "random",
        "backbone_sha256": None,
        "seed": seed,
    }


def learn_multi_policy(config: dict[str, Any]) -> dict[str, Any]:
    """Train Diffusion Policy, VQ-BET, or HIL-SERL Actor on an immutable Studio bundle."""
    import torch
    import torch.nn.functional as F
    from lerobot.configs.types import FeatureType, NormalizationMode, PolicyFeature
    from machine_telemetry import machine_telemetry
    from studio_training import BundleDataset, resolve_device

    output = Path(config["output"]).resolve()
    raw_params = dict(config["parameters"])
    provider = str(raw_params.get("provider", "")).lower()
    parameters = validate_multi_parameters(provider, raw_params)

    if (output / "experiment.json").exists() or (output / "policy").exists():
        raise ValueError("Training output already contains run evidence; choose a new job")

    torch_setup(parameters["seed"], parameters["threads"])
    device = resolve_device(torch, parameters.get("device", "auto"))
    steps = parameters["steps"]
    chunk = parameters["chunk_size"]
    img_sz = int(parameters["image_size"])
    image_hw = (img_sz, img_sz)
    progress = ProgressWriter(output)

    telemetry = dict(parameters, output=str(output), kind=f"studio_{provider}_train", device=device)
    with machine_telemetry(telemetry):
        dataset = BundleDataset(
            config["bundle"],
            release_id=parameters.get("release_id"),
            cancelled=lambda: (output / "cancel").exists(),
        )
        # VQ-BET officially uses 1 visual camera (head); HIL-SERL also uses fixed head camera +
        # proprioception for clean 50/50 vision-state balance without wrist-motion blur.
        used_cameras = [dataset.camera_names[0]] if provider in ("vqbet", "hil_serl") else list(dataset.camera_names)
        input_cameras = {name: f"observation.images.camera{i + 1}" for i, name in enumerate(used_cameras)}

        train_states = np.asarray(
            [frame["observation"] for eid in dataset.splits["train"] for frame in dataset.frames[eid]],
            dtype=np.float32,
        )
        train_actions = np.concatenate([dataset.labels[eid] for eid in dataset.splits["train"]], axis=0)
        # Pad MIN_MAX bounds slightly so tanh squashing / clip_sample_range=1.0 reaches exact gripper open/close targets
        pad_mm = 0.06 if provider == "hil_serl" else (0.02 if provider == "diffusion" else 0.0)
        stats = _compute_stats(
            train_states,
            train_actions,
            len(used_cameras),
            pad_minmax=pad_mm,
        )
        episodes = _preload_train_episodes(
            dataset,
            used_cameras,
            image_hw,
            cancelled=lambda: (output / "cancel").exists(),
        )
        if provider == "hil_serl":
            episodes = _prune_stationary_dwell_frames(episodes)

        in_feats: dict[str, PolicyFeature] = {
            "observation.state": PolicyFeature(type=FeatureType.STATE, shape=(dataset.state_dimension,)),
        }
        for i in range(len(used_cameras)):
            in_feats[f"observation.images.camera{i + 1}"] = PolicyFeature(
                type=FeatureType.VISUAL, shape=(3, image_hw[0], image_hw[1])
            )
        out_feats = {
            "action": PolicyFeature(type=FeatureType.ACTION, shape=(len(dataset.robot["action_names"]),))
        }

        backbone_weights, init_info = _configure_torch_backbone_cache(
            parameters["random_backbone"], parameters["seed"]
        )

        if provider == "diffusion":
            from lerobot.policies.diffusion.configuration_diffusion import DiffusionConfig
            from lerobot.policies.diffusion.modeling_diffusion import DiffusionPolicy

            cfg = DiffusionConfig(
                n_obs_steps=1,
                horizon=chunk,
                n_action_steps=parameters["n_action_steps"],
                input_features=in_feats,
                output_features=out_feats,
                normalization_mapping={
                    "VISUAL": NormalizationMode.MEAN_STD,
                    "STATE": NormalizationMode.MIN_MAX,
                    "ACTION": NormalizationMode.MIN_MAX,
                },
                vision_backbone="resnet18",
                pretrained_backbone_weights=backbone_weights,
                crop_shape=None,
                down_dims=(128, 256, 512),
                noise_scheduler_type="DDIM",
                prediction_type="sample",
                clip_sample=True,
                clip_sample_range=1.0,
                num_train_timesteps=100,
                num_inference_steps=int(parameters.get("num_inference_steps", 10)),
                device=device,
            )
            policy = DiffusionPolicy(cfg).to(device)
            norm_mode = "MIN_MAX"
            policy_title = "DIFFUSION"
            vq_steps = 0
        elif provider == "vqbet":
            from lerobot.policies.vqbet.configuration_vqbet import VQBeTConfig
            from lerobot.policies.vqbet.modeling_vqbet import VQBeTPolicy

            vq_steps = max(10, min(500, max(10, steps // 4)))
            if steps <= vq_steps:
                vq_steps = max(1, steps // 2)
            cfg = VQBeTConfig(
                n_obs_steps=1,
                n_action_pred_token=1,
                action_chunk_size=chunk,
                input_features=in_feats,
                output_features=out_feats,
                normalization_mapping={
                    "VISUAL": NormalizationMode.MEAN_STD,
                    "STATE": NormalizationMode.MEAN_STD,
                    "ACTION": NormalizationMode.MEAN_STD,
                },
                vision_backbone="resnet18",
                pretrained_backbone_weights=backbone_weights,
                crop_shape=None,
                vqvae_n_embed=32,
                vqvae_embedding_dim=128,
                vqvae_enc_hidden_dim=128,
                gpt_n_layer=4,
                gpt_n_head=4,
                gpt_hidden_dim=256,
                offset_loss_weight=100.0,
                n_vqvae_training_steps=vq_steps,
                device=device,
            )
            policy = VQBeTPolicy(cfg).to(device)
            norm_mode = "MEAN_STD"
            policy_title = "VQBET"
        elif provider == "hil_serl":
            from lerobot.policies.gaussian_actor.configuration_gaussian_actor import (
                ActorNetworkConfig,
                GaussianActorConfig,
            )
            from lerobot.policies.gaussian_actor.modeling_gaussian_actor import GaussianActorPolicy

            cfg = GaussianActorConfig(
                input_features=in_feats,
                output_features=out_feats,
                normalization_mapping={
                    "VISUAL": NormalizationMode.MEAN_STD,
                    "STATE": NormalizationMode.MIN_MAX,
                    "ACTION": NormalizationMode.MIN_MAX,
                },
                dataset_stats=stats,
                vision_encoder_name=None,
                freeze_vision_encoder=False,
                shared_encoder=False,
                image_encoder_hidden_dim=32,
                image_embedding_pooling_dim=8,
                state_encoder_hidden_dim=128,
                latent_dim=128,
                actor_network_kwargs=ActorNetworkConfig(hidden_dims=[256, 256, 256], activate_final=True),
                device=device,
            )
            policy = GaussianActorPolicy(cfg).to(device)
            norm_mode = "MIN_MAX"
            policy_title = "HIL_SERL"
            init_info = {"backbone": "gaussian_actor_cnn", "backbone_sha256": None, "seed": parameters["seed"]}
            vq_steps = 0
        else:
            raise ValueError(f"Unsupported multi-policy provider: {provider!r}")

        manifest = dataset.manifest()
        manifest.update(
            schema=POLICY_SCHEMA,
            policy=policy_title,
            provider=provider,
            language_conditioned=False,
            cameras=used_cameras,
            input_cameras=input_cameras,
            image_shape=[3, image_hw[0], image_hw[1]],
            input_schema={"state_dimension": dataset.state_dimension, "cameras": used_cameras},
            training_recipe={
                "provider": provider,
                "action_label_source": "requested_target",
                "chunk_size": chunk,
                "n_action_steps": parameters["n_action_steps"],
                "batch_size": parameters["batch_size"],
                "learning_rate": parameters["learning_rate"],
                "weight_decay": parameters["weight_decay"],
                "image_size": list(image_hw),
                "normalization": norm_mode,
                **({"n_vqvae_training_steps": vq_steps} if provider == "vqbet" else {}),
            },
            initialization=init_info,
            training_device=device,
            quality_assessed=False,
            simulator_evaluated=False,
            source={
                "adapter_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
                "torch": torch.__version__,
                "lerobot": "0.6.0",
            },
        )
        write_json(output / "experiment.json", manifest)

        optimizer = torch.optim.AdamW(
            policy.parameters(),
            lr=parameters["learning_rate"],
            weight_decay=parameters["weight_decay"],
        )
        scheduler = torch.optim.lr_scheduler.CosineAnnealingLR(
            optimizer, T_max=max(1, steps), eta_min=max(1e-6, parameters["learning_rate"] * 0.05)
        )
        rng = np.random.default_rng(parameters["seed"])
        device_cache = _prepare_gpu_cache(episodes, used_cameras, stats, norm_mode, device, torch)
        use_bf16 = device == "cuda" and torch.cuda.is_bf16_supported()

        completed = 0
        cancelled = False
        last_loss: float | None = None
        started = time.monotonic()

        def checkpoint_save(destination: Path) -> None:
            def save(directory: Path) -> None:
                policy.eval()
                if device == "cuda":
                    torch.cuda.synchronize()
                policy.to("cpu")
                policy.save_pretrained(directory)
                write_json(directory / "dataset-stats.json", stats)
                write_json(
                    directory / "policy-contract.json",
                    dict(
                        manifest,
                        training_step=completed,
                        completed_steps=completed,
                        cancelled=cancelled,
                    ),
                )
                state = {
                    "optimizer": optimizer.state_dict(),
                    "step": completed,
                    "device": device,
                    "provider": provider,
                    "torch_rng": torch.get_rng_state(),
                    "cuda_rng": torch.cuda.get_rng_state_all() if device == "cuda" else [],
                    "numpy_rng": rng.bit_generator.state,
                    "python_rng": random.getstate(),
                }
                if device == "mps":
                    state["mps_rng"] = torch.mps.get_rng_state()
                torch.save(state, directory / "trainer.pt")

            publish_directory(destination, save)
            write_json(
                output / "checkpoint.json",
                {
                    "directory": str(destination),
                    "training_step": completed,
                    "complete": True,
                    "cancelled": cancelled,
                },
            )

        def summary(phase: str, path: Path | None = None, error: BaseException | None = None) -> dict[str, Any]:
            result = {
                "provider": f"lerobot-{provider}",
                "policy_provider": provider,
                "phase": phase,
                "training_step": completed,
                "completed_steps": completed,
                "requested_steps": steps,
                "checkpoint": str(path) if path else None,
                "checkpoint_saved": bool(path),
                "cancelled": cancelled,
                "language_conditioned": False,
                "final_loss": last_loss,
                "quality_assessed": False,
                "simulator_evaluated": False,
                "device": device,
                "dataset_release_sha256": dataset.release["release_sha256"],
                "elapsed_seconds": time.monotonic() - started,
            }
            if error is not None:
                result["error"] = str(error)
            write_json(output / "training-summary.json", result)
            progress.write({"phase": phase, "step": completed, "total": steps, "training_step": completed})
            return result

        hil_intervention_steps = (
            {steps // 4: 1, steps // 2: 2}
            if (provider == "hil_serl" and steps >= 1000 and parameters.get("hil_serl_online", True))
            else {}
        )
        try:
            with (output / "steps.jsonl").open("x", encoding="utf-8") as stream:
                for step in range(1, steps + 1):
                    if (output / "cancel").exists():
                        cancelled = True
                        break
                    if step in hil_intervention_steps:
                        r_idx = hil_intervention_steps[step]
                        try:
                            online_eps = _collect_hil_serl_intervention_episodes(
                                dataset,
                                policy,
                                stats,
                                used_cameras,
                                image_hw,
                                device,
                                torch,
                                round_idx=r_idx,
                            )
                            if online_eps:
                                episodes.extend(online_eps)
                                device_cache = _prepare_gpu_cache(
                                    episodes, used_cameras, stats, norm_mode, device, torch
                                )
                        except Exception as hil_err:
                            print(f"HIL-SERL online intervention round {r_idx} skipped: {hil_err}", file=sys.stderr, flush=True)
                    policy.train()
                    optimizer.zero_grad(set_to_none=True)
                    tick = time.monotonic()

                    b = _sample_device_batch(
                        device_cache,
                        rng,
                        batch_size=parameters["batch_size"],
                        horizon=chunk,
                        torch_mod=torch,
                        photometric_jitter=True,
                    )

                    amp_ctx = (
                        torch.amp.autocast("cuda", dtype=torch.bfloat16)
                        if (use_bf16 and provider == "diffusion")
                        else torch.amp.autocast("cuda", enabled=False)
                    )
                    with amp_ctx:
                        if provider == "diffusion":
                            b["observation.state"] = b["observation.state"].unsqueeze(1)
                            for ci in range(len(used_cameras)):
                                k = f"observation.images.camera{ci + 1}"
                                b[k] = b[k].unsqueeze(1)
                            loss, metrics = policy.forward(b)
                        elif provider == "vqbet":
                            b_vq = {
                                "observation.state": b["observation.state"].unsqueeze(1),
                                "observation.images.camera1": b["observation.images.camera1"].unsqueeze(1),
                                "action": b["action"],
                            }
                            loss, metrics = policy.forward(b_vq)
                        elif provider == "hil_serl":
                            # Arm-only contraction perturbation (keep gripper dims 10..11 exact):
                            # because targets are absolute joint positions, perturbing arm state
                            # turns the 1-step GaussianActor into a contracting attractor back onto
                            # the exact trajectory centerline (eliminating O(T^2) compounding drift).
                            arm_noise = torch.randn_like(b["observation.state"]) * 0.012
                            arm_noise[:, 10:] = 0.0
                            obs_dict = {"observation.state": b["observation.state"] + arm_noise}
                            for ci in range(len(used_cameras)):
                                k = f"observation.images.camera{ci + 1}"
                                obs_dict[k] = b[k]
                            target = b["action"][:, 0, :]
                            _, _, means = policy.actor(obs_dict)
                            weights = torch.ones_like(target)
                            weights[:, 10] = 4.0
                            loss = (F.smooth_l1_loss(means, target, reduction="none", beta=0.05) * weights).mean() + 0.5 * (
                                F.mse_loss(means, target, reduction="none") * weights
                            ).mean()
                            metrics = {"l1": float(F.l1_loss(means, target).detach().cpu())}
                        else:
                            raise ValueError(provider)

                    if not torch.isfinite(loss):
                        raise RuntimeError(f"{provider} loss became nonfinite")
                    loss.backward()
                    grad = torch.nn.utils.clip_grad_norm_(policy.parameters(), 10.0)
                    if not torch.isfinite(grad):
                        raise RuntimeError(f"{provider} gradient became nonfinite")
                    optimizer.step()
                    if provider != "vqbet" or step > vq_steps:
                        scheduler.step()
                    completed = step
                    last_loss = float(loss.detach().cpu())

                    if step == 1 or step % 20 == 0 or step == steps:
                        row = {
                            "step": step,
                            "training_step": completed,
                            "loss": last_loss,
                            "gradient_norm": float(grad),
                            "seconds": time.monotonic() - tick,
                            **{k: float(v) for k, v in (metrics or {}).items() if isinstance(v, (int, float))},
                        }
                        stream.write(json.dumps(row, allow_nan=False) + "\n")
                        stream.flush()
                        progress.write({"phase": "training", "step": step, "total": steps, "loss": last_loss})

            cancelled = cancelled or (output / "cancel").exists()
            destination = output / "policy"
            checkpoint_save(destination)
            return summary("cancelled" if cancelled else "completed", destination)
        except BaseException as error:
            summary("failed", error=error)
            raise


class MultiPolicyRunner:
    """Unified deterministic inference wrapper for Diffusion, VQ-BET, and HIL-SERL checkpoints."""

    def __init__(self, checkpoint: Path, device: str, *, n_action_steps: int | None = None) -> None:
        import torch
        from lerobot.configs import PreTrainedConfig
        from safetensors.torch import load_model

        self.torch = torch
        self.device = device
        self.checkpoint = Path(checkpoint)
        self.manifest = read_json(self.checkpoint / "policy-contract.json")
        self.stats = read_json(self.checkpoint / "dataset-stats.json")
        self.provider = str(self.manifest.get("provider", "")).lower()
        if self.provider == "diffusion":
            from lerobot.policies.diffusion.configuration_diffusion import DiffusionConfig  # noqa: F401
            from lerobot.policies.diffusion.modeling_diffusion import DiffusionPolicy

            self.config = PreTrainedConfig.from_pretrained(self.checkpoint)
            self.config.device = device
            self.config.pretrained_backbone_weights = None
            self.policy = DiffusionPolicy(self.config)
            self.chunk_size = int(self.config.horizon)
            self.source_n_action_steps = int(self.config.n_action_steps)
            self.n_action_steps = int(n_action_steps or self.config.n_action_steps)
            act_norm = self.config.normalization_mapping.get("ACTION", "MIN_MAX")
            self.norm_mode = str(getattr(act_norm, "value", act_norm)).upper()
        elif self.provider == "vqbet":
            from lerobot.policies.vqbet.configuration_vqbet import VQBeTConfig  # noqa: F401
            from lerobot.policies.vqbet.modeling_vqbet import VQBeTPolicy

            self.config = PreTrainedConfig.from_pretrained(self.checkpoint)
            self.config.device = device
            self.config.pretrained_backbone_weights = None
            self.policy = VQBeTPolicy(self.config)
            self.chunk_size = int(self.config.action_chunk_size)
            self.source_n_action_steps = int(self.config.action_chunk_size)
            self.n_action_steps = int(n_action_steps or self.config.action_chunk_size)
            self.norm_mode = "MEAN_STD"
        elif self.provider == "hil_serl":
            from lerobot.policies.gaussian_actor.configuration_gaussian_actor import GaussianActorConfig  # noqa: F401
            from lerobot.policies.gaussian_actor.modeling_gaussian_actor import GaussianActorPolicy

            self.config = PreTrainedConfig.from_pretrained(self.checkpoint)
            self.config.device = device
            self.policy = GaussianActorPolicy(self.config)
            self.chunk_size = 1
            self.source_n_action_steps = 1
            self.n_action_steps = 1
            self.norm_mode = "MIN_MAX"
        else:
            raise ValueError(f"Unsupported multi-policy provider in checkpoint: {self.provider!r}")

        load_model(self.policy, str(self.checkpoint / "model.safetensors"), strict=True)
        self.policy.to(device).eval()
        self.cameras = dict(self.manifest["input_cameras"])
        self.visual_keys = list(self.cameras.values())
        self._queue: list[np.ndarray] = []
        self._step_counter = 0

    def reset(self) -> None:
        self._queue.clear()
        self._step_counter = 0
        if hasattr(self.policy, "reset"):
            self.policy.reset()

    def _prepare_obs(self, state: np.ndarray, images_by_cam: dict[str, np.ndarray]) -> dict[str, Any]:
        from PIL import Image

        norm_fn = _norm_mean_std if self.norm_mode == "MEAN_STD" else _norm_min_max
        st_norm = norm_fn(state.astype(np.float32), self.stats["observation.state"])
        obs: dict[str, Any] = {
            "observation.state": self.torch.from_numpy(st_norm[np.newaxis, :]).to(self.device),
        }
        for cam_name, feat_name in self.cameras.items():
            img = images_by_cam[cam_name]
            chw = self.config.input_features[feat_name].shape
            th, tw = int(chw[1]), int(chw[2])
            if img.shape[0] != th or img.shape[1] != tw:
                arr = _resize_bilinear_hw(img, th, tw) * np.float32(1.0 / 255.0)
            else:
                arr = img.astype(np.float32) * np.float32(1.0 / 255.0)
            arr = ((arr.transpose(2, 0, 1) - IMAGENET_MEAN) / IMAGENET_STD).astype(np.float32)
            obs[feat_name] = self.torch.from_numpy(np.ascontiguousarray(arr[np.newaxis, ...])).to(self.device)
        return obs

    def select_action(self, state: np.ndarray, images_by_cam: dict[str, np.ndarray]) -> np.ndarray:
        denorm_fn = _denorm_mean_std if self.norm_mode == "MEAN_STD" else _denorm_min_max
        if self._queue:
            return self._queue.pop(0)

        obs = self._prepare_obs(state, images_by_cam)
        with self.torch.inference_mode():
            if self.provider == "diffusion":
                obs_batch = {
                    "observation.state": obs["observation.state"].unsqueeze(1),
                    "observation.images": self.torch.stack(
                        [obs[k] for k in self.visual_keys], dim=1
                    ).unsqueeze(1),
                }
                noise = self.torch.zeros(
                    (1, self.chunk_size, len(self.manifest["action_names"])),
                    dtype=self.torch.float32,
                    device=self.device,
                )
                global_cond = self.policy.diffusion._prepare_global_conditioning(obs_batch)
                sample = self.policy.diffusion.conditional_sample(
                    batch_size=1,
                    global_cond=global_cond,
                    noise=noise,
                )
                raw_chunk = sample[0].detach().cpu().numpy()
            elif self.provider == "vqbet":
                obs_batch = {
                    "observation.state": obs["observation.state"].unsqueeze(1),
                    "observation.images": self.torch.stack(
                        [obs[k] for k in self.visual_keys], dim=1
                    ).unsqueeze(1),
                }
                # Deterministic greedy ArgMax matching static ONNX export 1:1
                orig_multinomial = self.torch.multinomial
                self.torch.multinomial = lambda probs, num_samples, *a, **kw: probs.argmax(dim=-1, keepdim=True)
                try:
                    out_t = self.policy.vqbet(obs_batch, rollout=True)
                finally:
                    self.torch.multinomial = orig_multinomial
                raw_chunk = out_t[0].detach().cpu().numpy()
            elif self.provider == "hil_serl":
                _, _, means = self.policy.actor(obs)
                raw_chunk = means.detach().cpu().numpy()  # (1, action_dim)
            else:
                raise ValueError(self.provider)

        denorm = denorm_fn(raw_chunk, self.stats["action"])
        if denorm.ndim == 1:
            denorm = denorm[np.newaxis, :]
        take = max(1, min(self.n_action_steps, len(denorm)))
        for k in range(take):
            self._queue.append(denorm[k].astype(np.float32))
        self._step_counter += 1
        return self._queue.pop(0)


if __name__ == "__main__":
    configuration = read_json(sys.argv[1])
    try:
        learn_multi_policy(configuration)
    except InterruptedError as error:
        write_json(
            Path(configuration["output"]) / "training-summary.json",
            {
                "phase": "cancelled",
                "cancelled": True,
                "checkpoint_saved": False,
                "training_step": 0,
                "quality_assessed": False,
                "message": str(error),
            },
        )
    except BaseException as error:
        summary_path = Path(configuration["output"]) / "training-summary.json"
        if not summary_path.exists():
            write_json(
                summary_path,
                {
                    "phase": "failed",
                    "cancelled": False,
                    "checkpoint_saved": False,
                    "training_step": 0,
                    "quality_assessed": False,
                    "error": str(error),
                },
            )
        raise
