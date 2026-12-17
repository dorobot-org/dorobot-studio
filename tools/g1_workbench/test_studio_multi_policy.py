"""Unit tests for multi-policy Studio training, model recognition, and export contracts."""

from __future__ import annotations

import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock

from studio_edge_export import (
    SOC_TIER_STATUS,
    _derive_profile_and_bindings,
    build_atc_command,
)
from studio_models import identify, validate
from studio_multi_policy import (
    MULTI_POLICY_PROVIDERS,
    POLICY_SCHEMA,
    default_parameters_for_provider,
    validate_multi_parameters,
)
from studio_runtime import Owner


class StudioMultiPolicyUnitTest(unittest.TestCase):
    def setUp(self):
        root = Path(__file__).resolve().parents[2] / "tmp/robotics/tests/multi-policy"
        root.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=root)
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)

    def test_validate_multi_parameters_defaults_and_bounds(self):
        for provider in MULTI_POLICY_PROVIDERS:
            defaults = default_parameters_for_provider(provider)
            validated = validate_multi_parameters(provider, {})
            self.assertEqual(validated["provider"], provider)
            self.assertEqual(validated["steps"], defaults["steps"])
            self.assertEqual(validated["chunk_size"], defaults["chunk_size"])
            self.assertEqual(validated["n_action_steps"], defaults["n_action_steps"])

        # Diffusion aligns horizon to multiples of 4 (>= 8) and clamps n_action_steps
        diff = validate_multi_parameters("diffusion", {"chunk_size": 10, "n_action_steps": 50})
        self.assertEqual(diff["chunk_size"], 12)
        self.assertEqual(diff["n_action_steps"], 12)

        # HIL-SERL always clamps chunk_size & n_action_steps to 1
        hil = validate_multi_parameters("hil_serl", {"chunk_size": 10, "n_action_steps": 5})
        self.assertEqual(hil["chunk_size"], 1)
        self.assertEqual(hil["n_action_steps"], 1)

        with self.assertRaises(ValueError):
            validate_multi_parameters("unknown_algo", {})
        with self.assertRaises(ValueError):
            validate_multi_parameters("vqbet", {"steps": 0})
        with self.assertRaises(ValueError):
            validate_multi_parameters("diffusion", {"batch_size": True})

    def test_identify_publish_and_edge_bindings_for_policy_contract(self):
        cases = [
            ("diffusion", "diffusion", {"horizon": 16, "n_action_steps": 8}, 16, 8, 3),
            ("vqbet", "vqbet", {"action_chunk_size": 10, "n_action_steps": 10}, 10, 10, 1),
            ("hil_serl", "gaussian_actor", {}, 1, 1, 1),
        ]
        for provider, cfg_type, extra_cfg, exp_chunk, exp_horizon, cam_count in cases:
            with self.subTest(provider=provider):
                ckpt = self.base / f"ckpt_{provider}"
                ckpt.mkdir()
                cams = ["head", "left_wrist", "right_wrist"][:cam_count]
                input_features = {
                    "observation.state": {"type": "STATE", "shape": [12]},
                    **{
                        f"observation.images.camera{i + 1}": {"type": "VISUAL", "shape": [3, 128, 128]}
                        for i in range(cam_count)
                    },
                }
                action_names = [f"j{i}" for i in range(10)] + ["left_gripper", "right_gripper"]
                robot_contract = {
                    "profile_id": "g1-23dof-rev-1-0-dex1-3cam-candidate-v1",
                    "camera_channels": ["head", "left_wrist", "right_wrist"],
                    "action_names": action_names,
                    "action_units": ["rad"] * 10 + ["m", "m"],
                }
                manifest = {
                    "schema": POLICY_SCHEMA,
                    "provider": provider,
                    "policy": provider.upper(),
                    "language_conditioned": False,
                    "action_label_source": "requested_target",
                    "training_step": 2500,
                    "diagnostic_only": False,
                    "cameras": cams,
                    "input_cameras": {c: f"observation.images.camera{i + 1}" for i, c in enumerate(cams)},
                    "action_names": action_names,
                    "robot_contract": robot_contract,
                    "training_recipe": {"chunk_size": exp_chunk, "n_action_steps": exp_horizon},
                    "task": {"robot_contract": robot_contract},
                }
                cfg = {
                    "type": cfg_type,
                    "input_features": input_features,
                    "output_features": {"action": {"type": "ACTION", "shape": [12]}},
                    **extra_cfg,
                }
                (ckpt / "policy-contract.json").write_text(json.dumps(manifest), encoding="utf-8")
                (ckpt / "config.json").write_text(json.dumps(cfg), encoding="utf-8")
                (ckpt / "model.safetensors").write_bytes(b"stub")
                (ckpt / "dataset-stats.json").write_text(json.dumps({"action": {"mean": [0.0] * 12, "std": [1.0] * 12}}), encoding="utf-8")

                found_provider, found_manifest = identify(ckpt)
                self.assertEqual(found_provider, provider)
                self.assertEqual(found_manifest["schema"], POLICY_SCHEMA)

                # Verify Owner.publish_model extracts exact provider & execution horizon
                owner = Owner.__new__(Owner)
                owner.emit = Mock()
                owner.publish_model(
                    {"job_id": f"train-{provider}"},
                    ckpt,
                    {"robot_profile": "g1-23dof-rev-1-0-dex1-3cam-candidate-v1"},
                    step=2500,
                    provenance={"provider": f"lerobot-{provider}", "phase": "completed"},
                )
                model = owner.emit.call_args.kwargs["model"]
                self.assertEqual(model["provenance"]["provider"], provider)
                self.assertEqual(
                    model["provenance"]["execution"],
                    {"chunk_size": exp_chunk, "source_n_action_steps": exp_horizon},
                )

                # Verify edge exporter profile & bindings derivation
                profile, bindings = _derive_profile_and_bindings(ckpt, cfg, manifest)
                self.assertEqual(profile["action_dim"], 12)
                self.assertEqual(len(profile["required_cameras"]), cam_count)
                self.assertEqual(bindings[-1]["shape"], [1, exp_chunk, 12])

    def test_identify_smolvla_g1_contract(self):
        ckpt = self.base / "ckpt_smolvla"
        ckpt.mkdir()
        manifest = {"schema": "dorobot.g1-smolvla.v1", "training_step": 1500}
        cfg = {"type": "smolvla", "chunk_size": 10, "n_action_steps": 10}
        (ckpt / "g1-contract.json").write_text(json.dumps(manifest), encoding="utf-8")
        (ckpt / "config.json").write_text(json.dumps(cfg), encoding="utf-8")
        provider, loaded = identify(ckpt)
        self.assertEqual(provider, "smolvla")
        self.assertEqual(loaded["training_step"], 1500)
        # Validate rejects unsupported/missing contracts cleanly
        with self.assertRaises((ValueError, FileNotFoundError)):
            validate(ckpt, {}, {}, {})

    def test_910b_reserved_not_online_and_310b1_310p3_supported(self):
        self.assertFalse(SOC_TIER_STATUS["Ascend910B"]["enabled"])
        self.assertEqual(SOC_TIER_STATUS["Ascend910B"]["status"], "NOT_ONLINE")
        self.assertEqual(SOC_TIER_STATUS["Ascend910B"]["evidence"], "NOT_ONLINE")
        for soc in ("Ascend310B1", "Ascend310P3"):
            self.assertTrue(SOC_TIER_STATUS[soc]["enabled"])
            self.assertEqual(SOC_TIER_STATUS[soc]["status"], "ATC_TARGET")
            self.assertEqual(SOC_TIER_STATUS[soc]["evidence"], "WAIT_DEVICE")
        with self.assertRaises(TypeError):
            SOC_TIER_STATUS["Ascend310B1"] = {}  # type: ignore[index]
        with self.assertRaises(TypeError):
            SOC_TIER_STATUS["Ascend310B1"]["status"] = "READY"  # type: ignore[index]
        bindings = [{"name": "observation.state", "source": "robot_state", "shape": [1, 7]}]
        with self.assertRaisesRegex(ValueError, "NOT_ONLINE"):
            build_atc_command("model.onnx", "model", "Ascend910B", bindings)
        cmd_310b1 = build_atc_command("model.onnx", "model", "Ascend310B1", bindings)
        self.assertIn("--soc_version=Ascend310B1", cmd_310b1)
        cmd_310p3 = build_atc_command("model.onnx", "model", "Ascend310P3", bindings)
        self.assertIn("--soc_version=Ascend310P3", cmd_310p3)


if __name__ == "__main__":
    unittest.main()
