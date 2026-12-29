"""Tests for LeRobot v3 dataset inspection and 4-tier export C3 sign-off bridges."""
import hashlib
import json
from pathlib import Path
import tempfile
import importlib.util
import unittest

HAS_LEROBOT = importlib.util.find_spec("lerobot") is not None

import pyarrow as pa
import pyarrow.parquet as pq

from studio_dataset_pipeline import _compute_rust_bundle_sha256, inspect_lerobot_v3_dataset
from studio_edge_export import build_tier_export_plan


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _write_lerobot_v3_fixture(root: Path, *, episodes: int = 2, with_manifest: bool = True, shared_file: bool = True) -> dict:
    meta = root / "meta"
    ep_meta_dir = meta / "episodes" / "chunk-000"
    data = root / "data" / "chunk-000"
    meta.mkdir(parents=True, exist_ok=True)
    ep_meta_dir.mkdir(parents=True, exist_ok=True)
    data.mkdir(parents=True, exist_ok=True)

    action_names = ["left_shoulder_pitch", "left_dex1_gripper"]
    info = {
        "codebase_version": "v3.0",
        "robot_type": "unitree_g1_23dof_dex1",
        "total_episodes": episodes,
        "total_frames": episodes * 3,
        "total_tasks": 1,
        "chunks_size": 1000,
        "data_files_size_in_mb": 100,
        "video_files_size_in_mb": 500,
        "fps": 20.0,
        "splits": {"train": f"0:{episodes}"},
        "data_path": "data/chunk-{chunk_index:03d}/file-{file_index:03d}.parquet",
        "video_path": None,
        "features": {
            "observation.state": {"dtype": "float32", "shape": [2], "names": action_names},
            "action": {"dtype": "float32", "shape": [2], "names": action_names},
            "timestamp": {"dtype": "float64", "shape": [1]},
            "frame_index": {"dtype": "int64", "shape": [1]},
            "episode_index": {"dtype": "int64", "shape": [1]},
            "index": {"dtype": "int64", "shape": [1]},
            "task_index": {"dtype": "int64", "shape": [1]},
        },
    }
    (meta / "info.json").write_text(json.dumps(info), encoding="utf-8")

    # Official LeRobot v3.0 meta/tasks.parquet with pandas schema metadata.
    pandas_meta = {
        "index_columns": ["task"],
        "column_indexes": [{"name": None, "field_name": None, "pandas_type": "unicode", "numpy_type": "object", "metadata": {"encoding": "UTF-8"}}],
        "columns": [
            {"name": "task_index", "field_name": "task_index", "pandas_type": "int64", "numpy_type": "int64", "metadata": None},
            {"name": "task", "field_name": "task", "pandas_type": "unicode", "numpy_type": "object", "metadata": None},
        ],
        "attributes": {},
        "creator": {"library": "pyarrow", "version": pa.__version__},
        "pandas_version": "2.2.0",
    }
    tasks_tbl = pa.table(
        {"task_index": pa.array([0], type=pa.int64()), "task": pa.array(["pick-place"], type=pa.string())}
    ).replace_schema_metadata({"pandas": json.dumps(pandas_meta)})
    tasks_pq = meta / "tasks.parquet"
    pq.write_table(tasks_tbl, tasks_pq)

    files = {
        "meta/info.json": _sha256(meta / "info.json"),
        "meta/tasks.parquet": _sha256(tasks_pq),
    }

    ep_indices, ep_tasks, ep_lens, d_chunks, d_files, from_ids, to_ids = [], [], [], [], [], [], []
    if shared_file:
        all_ep, all_fi, all_idx, all_ti, all_ts, all_st, all_ac = [], [], [], [], [], [], []
        gidx = 0
        for i in range(episodes):
            ep_indices.append(i)
            ep_tasks.append(["pick-place"])
            ep_lens.append(3)
            d_chunks.append(0)
            d_files.append(0)
            from_ids.append(gidx)
            to_ids.append(gidx + 3)
            for fi in range(3):
                all_ep.append(i)
                all_fi.append(fi)
                all_idx.append(gidx)
                all_ti.append(0)
                all_ts.append(fi * 0.05)
                all_st.append([0.1 + fi * 0.1, 0.2 + fi * 0.1])
                all_ac.append([0.15 + fi * 0.1, 0.25 + fi * 0.1])
                gidx += 1
        data_pq = data / "file-000.parquet"
        pq.write_table(
            pa.table(
                {
                    "episode_index": pa.array(all_ep, type=pa.int64()),
                    "frame_index": pa.array(all_fi, type=pa.int64()),
                    "index": pa.array(all_idx, type=pa.int64()),
                    "task_index": pa.array(all_ti, type=pa.int64()),
                    "timestamp": pa.array(all_ts, type=pa.float64()),
                    "observation.state": pa.array(all_st, type=pa.list_(pa.float32())),
                    "action": pa.array(all_ac, type=pa.list_(pa.float32())),
                }
            ),
            data_pq,
        )
        files["data/chunk-000/file-000.parquet"] = _sha256(data_pq)
    else:
        gidx = 0
        for i in range(episodes):
            ep_indices.append(i)
            ep_tasks.append(["pick-place"])
            ep_lens.append(3)
            d_chunks.append(0)
            d_files.append(i)
            from_ids.append(gidx)
            to_ids.append(gidx + 3)
            data_pq = data / f"file-{i:03d}.parquet"
            pq.write_table(
                pa.table(
                    {
                        "episode_index": pa.array([i, i, i], type=pa.int64()),
                        "frame_index": pa.array([0, 1, 2], type=pa.int64()),
                        "index": pa.array([gidx, gidx + 1, gidx + 2], type=pa.int64()),
                        "task_index": pa.array([0, 0, 0], type=pa.int64()),
                        "timestamp": pa.array([0.0, 0.05, 0.10], type=pa.float64()),
                        "observation.state": pa.array([[0.1, 0.2], [0.2, 0.3], [0.3, 0.4]], type=pa.list_(pa.float32())),
                        "action": pa.array([[0.15, 0.25], [0.25, 0.35], [0.35, 0.45]], type=pa.list_(pa.float32())),
                    }
                ),
                data_pq,
            )
            files[f"data/chunk-000/file-{i:03d}.parquet"] = _sha256(data_pq)
            gidx += 3

    ep_meta_pq = ep_meta_dir / "file-000.parquet"
    pq.write_table(
        pa.table(
            {
                "episode_index": pa.array(ep_indices, type=pa.int64()),
                "tasks": pa.array(ep_tasks, type=pa.list_(pa.string())),
                "length": pa.array(ep_lens, type=pa.int64()),
                "data/chunk_index": pa.array(d_chunks, type=pa.int64()),
                "data/file_index": pa.array(d_files, type=pa.int64()),
                "dataset_from_index": pa.array(from_ids, type=pa.int64()),
                "dataset_to_index": pa.array(to_ids, type=pa.int64()),
                "meta/episodes/chunk_index": pa.array([0] * episodes, type=pa.int64()),
                "meta/episodes/file_index": pa.array([0] * episodes, type=pa.int64()),
            }
        ),
        ep_meta_pq,
    )
    files["meta/episodes/chunk-000/file-000.parquet"] = _sha256(ep_meta_pq)

    if with_manifest:
        qa = {
            "total_frames": episodes * 3,
            "dropped_frames": 0,
            "missing_camera_frames": 0,
            "actual_hz": 20.0,
            "target_hz": 20.0,
        }
        manifest = {
            "schema_version": "dorobot.closed_loop.release/v1",
            "release_id": "test-rel-v5",
            "profile_id": "unitree_g1_23dof_dex1",
            "provenance": "sim",
            "format": "lerobot_v3",
            "cloud_records": [],
            "files": files,
            "qa": qa,
        }
        manifest["bundle_sha256"] = _compute_rust_bundle_sha256(manifest, files)
        (root / "dorobot_release_manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    return files


class ClosedLoopBridgeTests(unittest.TestCase):
    def test_inspect_lerobot_v3_dataset_valid_and_tamper_rejected(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write_lerobot_v3_fixture(root, episodes=2, with_manifest=True)
            report = inspect_lerobot_v3_dataset(root)
            self.assertTrue(report["valid"])
            self.assertEqual(report["codebase_version"], "v3.0")
            self.assertEqual(report["total_episodes"], 2)
            self.assertEqual(report["total_frames"], 6)
            self.assertEqual(report["state_dim"], 2)
            self.assertEqual(report["action_dim"], 2)
            self.assertTrue(report["release_manifest_verified"])

            # Tampering with info.json invalidates the manifest SHA check fail-closed.
            info_path = root / "meta" / "info.json"
            orig_info = info_path.read_text(encoding="utf-8")
            data = json.loads(orig_info)
            data["fps"] = 30.0
            info_path.write_text(json.dumps(data), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "digest mismatch"):
                inspect_lerobot_v3_dataset(root)
            info_path.write_text(orig_info, encoding="utf-8")

            # Extra unlisted file fails closed.
            extra = root / "extra.bin"
            extra.write_bytes(b"sneaky")
            with self.assertRaisesRegex(ValueError, "Unexpected unlisted"):
                inspect_lerobot_v3_dataset(root)
            extra.unlink()

            # Tampered QA or tampered bundle_sha256 fails closed.
            man_path = root / "dorobot_release_manifest.json"
            orig_man = man_path.read_text(encoding="utf-8")
            bad_qa = json.loads(orig_man)
            bad_qa["qa"]["actual_hz"] = 19.0
            man_path.write_text(json.dumps(bad_qa), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "bundle_sha256 mismatch"):
                inspect_lerobot_v3_dataset(root)
            bad_sha = json.loads(orig_man)
            bad_sha["bundle_sha256"] = "0" * 64
            man_path.write_text(json.dumps(bad_sha), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "bundle_sha256 mismatch"):
                inspect_lerobot_v3_dataset(root)
            man_path.write_text(orig_man, encoding="utf-8")

    def test_inspect_lerobot_v3_dataset_rejects_bad_version_or_missing_manifest_file(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _write_lerobot_v3_fixture(root, episodes=1, with_manifest=False)
            report = inspect_lerobot_v3_dataset(root)
            self.assertFalse(report["release_manifest_verified"])

            info_path = root / "meta" / "info.json"
            info_path.write_text(json.dumps({"codebase_version": "v2.1", "total_episodes": 1, "fps": 20}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "Unsupported codebase_version"):
                inspect_lerobot_v3_dataset(root)

    def test_build_tier_export_plan_enforces_cloud_gate_and_c3_signoff(self):
        bindings = [
            {"name": "observation.state", "source": "robot_state", "shape": [1, 12], "dtype": "float32"},
            {"name": "action", "source": "action", "shape": [1, 10, 12], "dtype": "float32"},
        ]

        with self.assertRaisesRegex(ValueError, "NOT_ONLINE"):
            build_tier_export_plan("cloud_910b", "m.onnx", "m", bindings)

        with self.assertRaisesRegex(ValueError, "Unknown compute tier"):
            build_tier_export_plan("unknown_tier", "m.onnx", "m", bindings)

        with self.assertRaisesRegex(ValueError, "strict bool"):
            build_tier_export_plan(
                "edge_310p",
                "m.onnx",
                "m",
                bindings,
                provenance="sim",
                target_env="real",
                sim_to_real_signed_off="false",  # type: ignore[arg-type]
            )

        with self.assertRaisesRegex(ValueError, "C3 Sim->Real sign-off required"):
            build_tier_export_plan(
                "edge_310p",
                "m.onnx",
                "m",
                bindings,
                provenance="sim",
                target_env="real",
                sim_to_real_signed_off=False,
            )

        # Bare bool without bound sign_off_record MUST be rejected.
        with self.assertRaisesRegex(ValueError, "sign-off record required"):
            build_tier_export_plan(
                "edge_310p",
                "m.onnx",
                "m",
                bindings,
                provenance="sim",
                target_env="real",
                sim_to_real_signed_off=True,
            )

        sha_a = "1" * 64
        sha_b = "2" * 64
        with self.assertRaisesRegex(ValueError, "does not match export tier"):
            build_tier_export_plan(
                "edge_310p",
                "m.onnx",
                "m",
                bindings,
                provenance="sim",
                target_env="real",
                sim_to_real_signed_off=True,
                sign_off_record={
                    "tier": "edge_20t",
                    "target_soc": "Ascend310P3",
                    "release_sha256": sha_a,
                    "checkpoint_sha256": sha_b,
                    "signer": "glight2000",
                    "evidence_note": "mismatched tier",
                },
            )
        with self.assertRaisesRegex(ValueError, "does not match tier SoC"):
            build_tier_export_plan(
                "edge_310p",
                "m.onnx",
                "m",
                bindings,
                provenance="sim",
                target_env="real",
                sim_to_real_signed_off=True,
                sign_off_record={
                    "tier": "edge_310p",
                    "target_soc": "Ascend310B1",
                    "release_sha256": sha_a,
                    "checkpoint_sha256": sha_b,
                    "signer": "glight2000",
                    "evidence_note": "mismatched soc",
                },
            )

        plan_5090 = build_tier_export_plan("edge_5090", "m.onnx", "m", bindings, provenance="sim", target_env="sim")
        self.assertEqual(plan_5090["soc"], "RTX5090")
        self.assertEqual(plan_5090["artifact"], "onnx_fp32_trt_fp16_ready")
        self.assertEqual(plan_5090["artifact_stage"], "onnx_pc_real")
        self.assertIsNone(plan_5090["atc_command"])

        for tier, expected_soc in (
            ("edge_310p", "Ascend310P3"),
            ("dora_pai", "Ascend310B1"),
            ("edge_20t", "Ascend310B1"),
        ):
            rec = {
                "tier": tier,
                "target_soc": expected_soc,
                "release_sha256": sha_a,
                "checkpoint_sha256": sha_b,
                "signer": "glight2000",
                "evidence_note": "bench checklist ok",
            }
            plan = build_tier_export_plan(
                tier,
                "m.onnx",
                "out/m",
                bindings,
                provenance="sim",
                target_env="real",
                sim_to_real_signed_off=True,
                sign_off_record=rec,
            )
            self.assertEqual(plan["soc"], expected_soc)
            self.assertEqual(plan["artifact"], "cann_om")
            self.assertIn(f"--soc_version={expected_soc}", plan["atc_command"])
            self.assertEqual(plan["sign_off_record"]["tier"], tier)

    @unittest.skipUnless(HAS_LEROBOT, "lerobot not installed")
    def test_studio_runtime_validate_and_train_lerobot_v3_and_tier_gates(self):
        import threading
        from unittest import mock

        from studio_agent import orchestration_issues
        from studio_dataset_pipeline import prepare_training_bundle
        from studio_runtime import Owner
        from studio_training import run_training

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            ds_dir = root / "ds"
            _write_lerobot_v3_fixture(ds_dir, episodes=2, with_manifest=True)

            # 1. studio_runtime Owner.dataset_operation('validate_dataset') on LeRobot v3
            worker = Owner(root / "runtime", lambda _evt: None)
            try:
                context = {
                    "request_id": "req-v3-val",
                    "job_id": "job-v3-val",
                    "generation": 1,
                    "request": {
                        "operation": "validate_dataset",
                        "dataset": {"id": "ds-v3", "version": 1},
                        "parameters": {},
                    },
                    "resources": {
                        "datasets": {
                            "ds-v3@1": {
                                "meta": {"reference": {"id": "ds-v3", "version": 1}},
                                "task": {"id": "task-1", "version": 1},
                                "path": str(ds_dir),
                                "validation": "unvalidated",
                            }
                        }
                    },
                }
                ok, evidence, msg = worker.dataset_operation(context)
                self.assertTrue(ok)
                self.assertEqual(evidence["format"], "lerobot_v3")
                self.assertEqual(evidence["total_episodes"], 2)
                self.assertEqual(evidence["total_frames"], 6)
                self.assertEqual(len(evidence["episodes"]), 2)
                self.assertTrue(evidence["release_manifest_verified"])
                self.assertIn("LeRobot v3", msg)

                # 2. Tampering fails closed in validate_dataset
                info_path = ds_dir / "meta" / "info.json"
                orig_info = info_path.read_text(encoding="utf-8")
                tampered = json.loads(orig_info)
                tampered["fps"] = 99.0
                info_path.write_text(json.dumps(tampered), encoding="utf-8")
                with self.assertRaisesRegex(ValueError, "digest mismatch"):
                    worker.dataset_operation(context)
                info_path.write_text(orig_info, encoding="utf-8")

                # 3. Real 2-step official LeRobot ACT training directly on LeRobot v3 Parquet dataset
                prep = prepare_training_bundle(
                    {"path": str(ds_dir), "validation": "validated", "meta": {"reference": {"id": "ds-v3", "version": 1}}},
                    root / "prep",
                )
                self.assertEqual(prep["format"], "lerobot_v3")
                train_out = root / "train-out"
                result = run_training(
                    prep["bundle_path"],
                    train_out,
                    {
                        "provider": "act",
                        "steps": 2,
                        "batch_size": 2,
                        "microbatch_size": 1,
                        "chunk_size": 4,
                        "n_action_steps": 2,
                        "device": "cpu",
                        "threads": 2,
                        "seed": 7,
                        "release_id": prep["release_id"],
                    },
                    lambda _m: None,
                    threading.Event(),
                )
                self.assertEqual(result["phase"], "completed")
                self.assertEqual(result["training_step"], 2)
                ckpt = Path(result["checkpoint"])
                for fname in ("model.safetensors", "config.json", "act-contract.json", "dataset-stats.json", "trainer.pt"):
                    self.assertTrue((ckpt / fname).is_file(), f"missing {fname}")

                # 4. studio_runtime export_edge_onnx enforces cloud_910b NOT_ONLINE and C3 sim->real BEFORE exporting
                export_ctx = {
                    "request_id": "req-export-gate",
                    "job_id": "job-export-gate",
                    "generation": 1,
                    "request": {
                        "operation": "native_operation",
                        "model": {"id": "m1", "version": 1},
                        "parameters": {
                            "operation": "export_edge_onnx",
                            "compute_tier": "cloud_910b",
                        },
                    },
                    "resources": {
                        "models": {
                            "m1@1": {
                                "meta": {"reference": {"id": "m1", "version": 1}},
                                "path": str(ckpt),
                            }
                        }
                    },
                }
                with mock.patch("studio_edge_export.export_studio_policy_to_edge_onnx") as mocked_export:
                    with self.assertRaisesRegex(ValueError, "NOT_ONLINE"):
                        worker.execute(export_ctx)
                    mocked_export.assert_not_called()

                    export_ctx["request"]["parameters"].update(
                        compute_tier="edge_310p",
                        provenance="sim",
                        target_env="real",
                        sim_to_real_signed_off="false",
                    )
                    with self.assertRaisesRegex(ValueError, "strict bool"):
                        worker.execute(export_ctx)
                    mocked_export.assert_not_called()

                    export_ctx["request"]["parameters"]["sim_to_real_signed_off"] = False
                    with self.assertRaisesRegex(ValueError, "C3 Sim->Real sign-off required"):
                        worker.execute(export_ctx)
                    mocked_export.assert_not_called()

                    # Bare True without sign_off_record MUST fail before exporting.
                    export_ctx["request"]["parameters"]["sim_to_real_signed_off"] = True
                    export_ctx["request"]["parameters"].pop("sign_off_record", None)
                    with self.assertRaisesRegex(ValueError, "sign-off record required"):
                        worker.execute(export_ctx)
                    mocked_export.assert_not_called()

                    # sign_off_record with mismatched checkpoint_sha256 MUST fail before exporting.
                    export_ctx["request"]["parameters"]["sign_off_record"] = {
                        "tier": "edge_310p",
                        "target_soc": "Ascend310P3",
                        "release_sha256": json.loads((ckpt / "act-contract.json").read_text(encoding="utf-8"))["dataset_release_sha256"],
                        "checkpoint_sha256": "f" * 64,
                        "signer": "glight2000",
                        "evidence_note": "bad ckpt sha",
                    }
                    with self.assertRaisesRegex(ValueError, "checkpoint_sha256 does not match"):
                        worker.execute(export_ctx)
                    mocked_export.assert_not_called()
            finally:
                worker.stop.set()
                worker.executor.join(timeout=2)
                worker.frames.join(timeout=2)

            # 5. studio_agent.orchestration_issues gates handless profile_id via parameters or document
            a3_doc = {
                "parameters": {"profile_id": "agibot_a3_vlm_nav", "timeout_sim_s": 10},
                "steps": [{"skill": {"id": "grasp", "version": 1}, "simulation_stub": False, "arguments": {}}],
            }
            issues = orchestration_issues(a3_doc, {})
            self.assertTrue(any("agibot_a3_vlm_nav" in msg for msg in issues), f"got {issues}")

            g1_doc = {
                "parameters": {"profile_id": "unitree_g1_23dof_dex1", "timeout_sim_s": 10},
                "steps": [{"skill": {"id": "nav", "version": 1}, "simulation_stub": True, "arguments": {}}],
            }
            self.assertEqual(orchestration_issues(g1_doc, {}), [])

            a3_stub_doc = {
                "parameters": {"profile_id": "agibot_a3_vlm_nav", "timeout_sim_s": 10},
                "steps": [{"skill": {"id": "nav", "version": 1}, "simulation_stub": True, "arguments": {}}],
            }
            self.assertEqual(orchestration_issues(a3_stub_doc, {}), [])

    @unittest.skipUnless(HAS_LEROBOT, "lerobot not installed")
    def test_rejects_legacy_jsonl_and_enforces_s5_train_contract_export_chain(self):
        import threading
        import numpy as np
        from studio_edge_export import _derive_profile_and_bindings
        from studio_models import contract as model_contract
        from studio_training import LeRobotV3Dataset, learn, run_training

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            # 1. Legacy .jsonl-only v2.1 layout MUST be rejected.
            legacy = root / "legacy"
            (legacy / "meta").mkdir(parents=True)
            (legacy / "meta" / "info.json").write_text(json.dumps({"codebase_version": "v3.0", "total_episodes": 1, "fps": 20}), encoding="utf-8")
            (legacy / "meta" / "episodes.jsonl").write_text('{"episode_index":0,"length":1}\n', encoding="utf-8")
            (legacy / "meta" / "tasks.jsonl").write_text('{"task_index":0,"task":"t"}\n', encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "legacy .jsonl-only"):
                inspect_lerobot_v3_dataset(legacy)

            # 2. Single-episode v3 sets diagnostic_only=True and rejects split='val'.
            one_ep = root / "one-ep"
            _write_lerobot_v3_fixture(one_ep, episodes=1, with_manifest=True)
            ds_one = LeRobotV3Dataset(one_ep)
            self.assertTrue(ds_one.diagnostic_only)
            with self.assertRaisesRegex(ValueError, "no episodes in split='val'"):
                ds_one.sample(np.random.default_rng(0), split="val")

            # 3. Unreleased v3 dataset is rejected by learn() unless allow_unreleased_v3=True.
            unrel = root / "unrel"
            _write_lerobot_v3_fixture(unrel, episodes=2, with_manifest=False)
            with self.assertRaisesRegex(ValueError, "verified dorobot_release_manifest.json"):
                learn({
                    "bundle": str(unrel),
                    "output": str(root / "unrel-out"),
                    "parameters": {"steps": 1, "batch_size": 1, "microbatch_size": 1, "chunk_size": 2, "n_action_steps": 1, "device": "cpu", "threads": 1},
                })

            # 4. S5 E2E: Official shared-file v3 -> 2-step ACT -> studio_models.contract -> _derive_profile_and_bindings -> 310P ATC plan.
            ds_dir = root / "shared-v3"
            _write_lerobot_v3_fixture(ds_dir, episodes=2, with_manifest=True, shared_file=True)
            train_out = root / "shared-train"
            res = run_training(
                str(ds_dir),
                train_out,
                {
                    "provider": "act",
                    "steps": 2,
                    "batch_size": 2,
                    "microbatch_size": 1,
                    "chunk_size": 4,
                    "n_action_steps": 2,
                    "device": "cpu",
                    "threads": 2,
                    "seed": 11,
                },
                lambda _m: None,
                threading.Event(),
            )
            self.assertEqual(res["phase"], "completed")
            ckpt = Path(res["checkpoint"])
            manifest, cfg_json, _ = model_contract(ckpt)
            self.assertEqual(manifest["action_names"], ["left_shoulder_pitch", "left_dex1_gripper"])
            self.assertEqual(manifest["robot_contract"]["action_units"], ["rad", "normalized"])
            profile_dict, io_bindings = _derive_profile_and_bindings(ckpt, cfg_json, manifest)
            self.assertEqual(profile_dict["joint_names"], ["left_shoulder_pitch", "left_dex1_gripper"])
            self.assertEqual(profile_dict["units"], ["rad", "normalized"])
            self.assertTrue(any(b["name"] == "observation.environment_state" for b in io_bindings))
            plan = build_tier_export_plan(
                "edge_310p",
                "m.onnx",
                "out/m",
                io_bindings,
                provenance="sim",
                target_env="sim",
            )
            self.assertIn("--input_shape=\"observation.state:", plan["atc_command"])
            self.assertIn("observation.environment_state:", plan["atc_command"])

    def test_export_profile_fidelity_and_empty_soc_uv_fallback(self):
        from types import SimpleNamespace
        from unittest import mock

        from studio_edge_export import _derive_profile_and_bindings, export_studio_policy_to_edge_onnx

        with tempfile.TemporaryDirectory() as td:
            ckpt = Path(td) / "ckpt"
            ckpt.mkdir()
            (ckpt / "config.json").write_text(json.dumps({"type": "act", "chunk_size": 4}), encoding="utf-8")

            # B601 preserves exact max_delta_per_step (min 0.007) and gripper upper 1.0.
            b_prof, _ = _derive_profile_and_bindings(
                ckpt,
                {"type": "act", "chunk_size": 4},
                {"robot_contract": {"profile_id": "rebot_b601_rs"}},
            )
            self.assertAlmostEqual(min(b_prof["max_delta_per_step"]), 0.007, places=6)
            self.assertAlmostEqual(b_prof["action_upper"][-1], 1.0, places=6)

            # Dex1 bringup preserves max_delta_per_step 0.02.
            d_prof, _ = _derive_profile_and_bindings(
                ckpt,
                {"type": "act", "chunk_size": 4},
                {"robot_contract": {"profile_id": "unitree_g1_23dof_dex1_real_bringup"}},
            )
            self.assertAlmostEqual(d_prof["max_delta_per_step"][0], 0.02, places=6)

            # Dora Max preserves control_topic dora_max/whole_body_commands.
            dm_prof, _ = _derive_profile_and_bindings(
                ckpt,
                {"type": "act", "chunk_size": 4},
                {"robot_contract": {"profile_id": "dora_max"}},
            )
            self.assertEqual(dm_prof["control_topic"], "dora_max/whole_body_commands")

            # soc_versions=() in uv fallback passes --soc-version none instead of IndexError.
            out_dir = Path(td) / "out"
            out_dir.mkdir()
            (out_dir / "ckpt.export_report.json").write_text(json.dumps({"passed": True}), encoding="utf-8")
            with mock.patch("studio_edge_export.importlib.util.find_spec", return_value=None), \
                 mock.patch("studio_edge_export._find_uv_executable", return_value="uv"), \
                 mock.patch("studio_edge_export.subprocess.run", return_value=SimpleNamespace(returncode=0, stderr="")) as mocked_run:
                res = export_studio_policy_to_edge_onnx(ckpt, out_dir, soc_versions=())
                self.assertTrue(res["passed"])
                argv = mocked_run.call_args[0][0]
                idx = argv.index("--soc-version")
                self.assertEqual(argv[idx + 1], "none")

    def test_train_worker_emits_step_epoch_loss_and_lr_and_guards_nonfinite(self):
        import io
        from types import SimpleNamespace
        from unittest import mock

        import train_worker

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            ds = root / "ds"
            ds.mkdir()
            out = root / "out"
            out.mkdir()
            ckpt = out / "policy"
            ckpt.mkdir()
            sha = "a" * 64
            cfg_path = root / "cfg.json"
            cfg_path.write_text(
                json.dumps(
                    {
                        "job_id": "j-tel",
                        "dataset_release_sha256": sha,
                        "dataset_path": str(ds),
                        "output_dir": str(out),
                        "parameters": {"steps": 4, "steps_per_epoch": 2, "learning_rate": 2e-5},
                    }
                ),
                encoding="utf-8",
            )

            def fake_run(_ds, _out, _params, on_progress, _cancel):
                on_progress(json.dumps({"phase": "training", "step": 1, "total": 4, "loss": 0.5, "lr": 1.5e-5}))
                on_progress(json.dumps({"phase": "training", "step": 3, "total": 4, "loss": float("nan"), "lr": float("inf")}))
                return {
                    "dataset_release_sha256": sha,
                    "checkpoint": str(ckpt),
                    "completed_steps": 4,
                    "final_loss": 0.1,
                }

            fake_mod = SimpleNamespace(run_training=fake_run)
            buf = io.StringIO()
            with mock.patch.dict("sys.modules", {"studio_training": fake_mod}), mock.patch("sys.stdout", buf):
                rc = train_worker._run_job(cfg_path, parent_watchdog=False)
            self.assertEqual(rc, 0)
            events = [
                json.loads(line[len(train_worker.EVENT_PREFIX):])
                for line in buf.getvalue().splitlines()
                if line.startswith(train_worker.EVENT_PREFIX)
            ]
            prog = [e for e in events if e.get("type") == "progress"]
            self.assertEqual(len(prog), 2)
            self.assertEqual(prog[0]["step"], 1)
            self.assertEqual(prog[0]["total_steps"], 4)
            self.assertEqual(prog[0]["epoch"], 1)
            self.assertEqual(prog[0]["total_epochs"], 2)
            self.assertAlmostEqual(prog[0]["loss"], 0.5)
            self.assertAlmostEqual(prog[0]["lr"], 1.5e-5)
            self.assertEqual(prog[1]["step"], 3)
            self.assertEqual(prog[1]["epoch"], 2)
            self.assertEqual(prog[1]["loss"], 0.0)
            self.assertAlmostEqual(prog[1]["lr"], 2e-5)

    def test_isolated_worker_allowlist_imports_and_profile_resolution(self):
        import os
        import re
        import shutil
        import subprocess
        import sys

        workbench_dir = Path(__file__).resolve().parent
        repo_root = workbench_dir.parent.parent
        ssh_prov = repo_root / "crates" / "dorobot-robotics-ui" / "src" / "closed_loop" / "ssh_provision.rs"
        source = ssh_prov.read_text(encoding="utf-8")
        match = re.search(
            r"pub const WORKER_ALLOWLIST_SCRIPTS:\s*&\[&str\]\s*=\s*&\[(.*?)\];",
            source,
            re.S,
        )
        self.assertIsNotNone(match, "WORKER_ALLOWLIST_SCRIPTS not found in ssh_provision.rs")
        allowlist = re.findall(r'"([^"]+)"', match.group(1))
        self.assertIn("machine_telemetry.py", allowlist)
        for name in allowlist:
            self.assertTrue((workbench_dir / name).is_file(), f"Missing allowlisted file: {name}")

        with tempfile.TemporaryDirectory() as td:
            iso = Path(td).resolve()
            for name in allowlist:
                shutil.copy2(workbench_dir / name, iso / name)
            probe = (
                "import sys; from pathlib import Path; "
                f"iso = Path({str(iso)!r}).resolve(); "
                f"wb = Path({str(workbench_dir.resolve())!r}).resolve(); "
                f"repo = Path({str(repo_root.resolve())!r}).resolve(); "
                "sys.path = [p for p in sys.path if p and Path(p).resolve() not in (wb, repo) and wb not in Path(p).resolve().parents]; "
                "sys.path.insert(0, str(iso)); "
                "import train_worker, studio_training, studio_dataset_pipeline, studio_edge_export, act_baseline, studio_models, machine_telemetry; "
                "assert Path(studio_training.__file__).resolve().parent == iso; "
                "assert callable(studio_training.run_training); "
                "assert callable(studio_dataset_pipeline.inspect_lerobot_v3_dataset); "
                "prof = studio_edge_export._load_real_robot_profile('unitree_g1_23dof_dex1'); "
                "assert isinstance(prof, dict), f'expected dict, got {type(prof)}'; "
                "assert prof.get('robot_type') == 'unitree_g1_23dof_dex1', prof; "
                "print('ISOLATED_OK')"
            )
            env = dict(os.environ)
            env["PYTHONPATH"] = ""
            res = subprocess.run(
                [sys.executable, "-c", probe],
                cwd=str(iso),
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(
                res.returncode,
                0,
                f"Isolated allowlist import failed:\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}",
            )
            self.assertIn("ISOLATED_OK", res.stdout)

    def test_train_worker_emits_structured_failed_event_on_import_error(self):
        import io
        from unittest import mock

        import train_worker

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            ds = root / "ds"
            ds.mkdir()
            out = root / "out"
            out.mkdir()
            cfg_path = root / "cfg.json"
            cfg_path.write_text(
                json.dumps(
                    {
                        "job_id": "j-import-fail",
                        "dataset_release_sha256": "b" * 64,
                        "dataset_path": str(ds),
                        "output_dir": str(out),
                        "parameters": {"steps": 1},
                    }
                ),
                encoding="utf-8",
            )
            buf = io.StringIO()
            with mock.patch.dict("sys.modules", {"studio_training": None}), mock.patch("sys.stdout", buf):
                rc = train_worker._run_job(cfg_path, parent_watchdog=False)
            self.assertEqual(rc, 1)
            events = [
                json.loads(line[len(train_worker.EVENT_PREFIX):])
                for line in buf.getvalue().splitlines()
                if line.startswith(train_worker.EVENT_PREFIX)
            ]
            failed = [e for e in events if e.get("type") == "failed"]
            self.assertEqual(len(failed), 1, events)
            self.assertEqual(failed[0]["job_id"], "j-import-fail")
            self.assertTrue(failed[0].get("reason"))

    def test_act_baseline_backbone_path_checks_home_torch_checkpoints(self):
        import os
        from unittest import mock

        import act_baseline

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            fake_home = root / "home"
            fake_proj = root / "proj"
            ckpt = fake_home / ".cache" / "torch" / "checkpoints" / "resnet18-f37072fd.pth"
            ckpt.parent.mkdir(parents=True, exist_ok=True)
            fake_proj.mkdir(parents=True, exist_ok=True)
            ckpt.write_bytes(b"placeholder")
            env_patch = {k: v for k, v in os.environ.items() if k != "TORCH_HOME"}
            with (
                mock.patch.dict(os.environ, env_patch, clear=True),
                mock.patch.object(Path, "home", return_value=fake_home),
                mock.patch.object(act_baseline, "PROJECT", fake_proj),
            ):
                resolved = act_baseline.backbone_path()
            self.assertEqual(resolved, ckpt)


if __name__ == "__main__":
    unittest.main()
