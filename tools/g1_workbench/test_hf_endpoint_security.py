"""Regression tests verifying HF endpoints default to official HuggingFace and never leak tokens."""

from __future__ import annotations

import importlib
import importlib.util
import os
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest.mock import patch

WORKBENCH_DIR = Path(__file__).resolve().parent
REPO_ROOT = WORKBENCH_DIR.parent.parent
if str(WORKBENCH_DIR) not in sys.path:
    sys.path.insert(0, str(WORKBENCH_DIR))


def _load_capture_hub():
    hub_path = REPO_ROOT / "tools" / "capture" / "hub.py"
    spec = importlib.util.spec_from_file_location("dorobot_studio_capture_hub_test", hub_path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class HfEndpointSecurityTests(unittest.TestCase):
    def test_prepare_vla_import_does_not_mutate_hf_endpoint(self) -> None:
        env = {k: v for k, v in os.environ.items() if k not in {"HF_ENDPOINT", "HF_HUB_DISABLE_IMPLICIT_TOKEN"}}
        with patch.dict(os.environ, env, clear=True):
            sys.modules.pop("prepare_vla", None)
            mod = importlib.import_module("prepare_vla")
            self.assertNotIn("HF_ENDPOINT", os.environ)
            self.assertEqual(mod.resolve_hf_endpoint(), "https://huggingface.co")

    def test_prepare_vla_defaults_to_official_and_passes_token_false(self) -> None:
        calls: list[dict[str, object]] = []
        fake_hf = types.ModuleType("huggingface_hub")
        fake_const = types.ModuleType("huggingface_hub.constants")
        fake_const.HF_HUB_DISABLE_IMPLICIT_TOKEN = False  # type: ignore[attr-defined]

        def _fake_snapshot(repo_id: str, **kwargs: object) -> str:
            calls.append({"repo_id": repo_id, **kwargs})
            return f"/fake/{repo_id}"

        fake_hf.snapshot_download = _fake_snapshot  # type: ignore[attr-defined]

        env = {k: v for k, v in os.environ.items() if k not in {"HF_ENDPOINT", "HF_HUB_DISABLE_IMPLICIT_TOKEN"}}
        with (
            patch.dict(os.environ, env, clear=True),
            patch.dict(sys.modules, {"huggingface_hub": fake_hf, "huggingface_hub.constants": fake_const}),
        ):
            import prepare_vla

            base, vlm = prepare_vla.prepare(include_base=True, local_files_only=True)
            self.assertEqual(base, "/fake/lerobot/smolvla_base")
            self.assertEqual(vlm, "/fake/HuggingFaceTB/SmolVLM2-500M-Video-Instruct")
            self.assertNotIn("HF_ENDPOINT", os.environ)
            self.assertEqual(len(calls), 2)
            for call in calls:
                self.assertEqual(call["endpoint"], "https://huggingface.co")
                self.assertIs(call["token"], False)

        # Explicit mirror disables implicit tokens and passes endpoint + token=False
        calls.clear()
        fake_const.HF_HUB_DISABLE_IMPLICIT_TOKEN = False  # type: ignore[attr-defined]
        mirror_env = {**env, "HF_ENDPOINT": "https://hf-mirror.com/"}
        with (
            patch.dict(os.environ, mirror_env, clear=True),
            patch.dict(sys.modules, {"huggingface_hub": fake_hf, "huggingface_hub.constants": fake_const}),
        ):
            import prepare_vla

            prepare_vla.prepare(include_base=False, local_files_only=True)
            self.assertEqual(os.environ.get("HF_HUB_DISABLE_IMPLICIT_TOKEN"), "1")
            self.assertTrue(fake_const.HF_HUB_DISABLE_IMPLICIT_TOKEN)
            self.assertEqual(len(calls), 1)
            self.assertEqual(calls[0]["endpoint"], "https://hf-mirror.com")
            self.assertIs(calls[0]["token"], False)

        # Reject non-HTTPS or credentialed HF_ENDPOINT
        for bad_url in ("http://hf-mirror.com", "https://user:pass@hf-mirror.com"):
            with patch.dict(os.environ, {**env, "HF_ENDPOINT": bad_url}, clear=True):
                import prepare_vla

                with self.assertRaises(ValueError):
                    prepare_vla.resolve_hf_endpoint()

    def test_capture_hub_pull_defaults_official_and_blocks_token_on_mirror(self) -> None:
        hub = _load_capture_hub()
        calls: list[dict[str, object]] = []
        fake_hf = types.ModuleType("huggingface_hub")
        fake_utils = types.ModuleType("huggingface_hub.utils")
        fake_const = types.ModuleType("huggingface_hub.constants")
        fake_const.HF_HUB_DISABLE_IMPLICIT_TOKEN = False  # type: ignore[attr-defined]
        fake_utils.validate_repo_id = lambda _repo: None  # type: ignore[attr-defined]

        def _fake_snapshot(**kwargs: object) -> str:
            calls.append(dict(kwargs))
            dest = Path(str(kwargs["local_dir"]))
            (dest / "meta").mkdir(parents=True, exist_ok=True)
            (dest / "meta" / "info.json").write_text("{}", encoding="utf-8")
            return str(dest)

        fake_hf.snapshot_download = _fake_snapshot  # type: ignore[attr-defined]
        fake_hf.HfApi = object  # type: ignore[attr-defined]

        base_env = {k: v for k, v in os.environ.items() if k not in {"HF_ENDPOINT", "HF_HUB_DISABLE_IMPLICIT_TOKEN"}}
        with tempfile.TemporaryDirectory() as td:
            # Default: official endpoint, does not inject hf-mirror
            dest_official = Path(td) / "official"
            with (
                patch.dict(os.environ, base_env, clear=True),
                patch.dict(
                    sys.modules,
                    {
                        "huggingface_hub": fake_hf,
                        "huggingface_hub.utils": fake_utils,
                        "huggingface_hub.constants": fake_const,
                    },
                ),
            ):
                hub.run_transfer("pull", "owner/dataset", dest_official)
                self.assertNotIn("HF_ENDPOINT", os.environ)
                self.assertEqual(calls[-1]["endpoint"], "https://huggingface.co")
                self.assertNotIn("token", calls[-1])

            # Explicit mirror: disables implicit token AND passes token=False
            dest_mirror = Path(td) / "mirror"
            with (
                patch.dict(os.environ, {**base_env, "HF_ENDPOINT": "https://hf-mirror.com"}, clear=True),
                patch.dict(
                    sys.modules,
                    {
                        "huggingface_hub": fake_hf,
                        "huggingface_hub.utils": fake_utils,
                        "huggingface_hub.constants": fake_const,
                    },
                ),
            ):
                hub.run_transfer("pull", "owner/dataset", dest_mirror)
                self.assertEqual(os.environ.get("HF_HUB_DISABLE_IMPLICIT_TOKEN"), "1")
                self.assertTrue(fake_const.HF_HUB_DISABLE_IMPLICIT_TOKEN)
                self.assertEqual(calls[-1]["endpoint"], "https://hf-mirror.com")
                self.assertIs(calls[-1]["token"], False)

            # Mirror auth error gives clear guidance rather than retrying with credentials
            def _boom(**_kwargs: object) -> str:
                raise OSError("401 Unauthorized")

            fake_hf.snapshot_download = _boom  # type: ignore[attr-defined]
            dest_fail = Path(td) / "mirror_private"
            with (
                patch.dict(os.environ, {**base_env, "HF_ENDPOINT": "https://hf-mirror.com"}, clear=True),
                patch.dict(
                    sys.modules,
                    {
                        "huggingface_hub": fake_hf,
                        "huggingface_hub.utils": fake_utils,
                        "huggingface_hub.constants": fake_const,
                    },
                ),
            ):
                with self.assertRaises(RuntimeError) as ctx:
                    hub.run_transfer("pull", "owner/private-dataset", dest_fail)
                self.assertIn("https://huggingface.co", str(ctx.exception))
                self.assertIn("token leakage", str(ctx.exception))

    def test_capture_hub_push_blocks_untrusted_endpoint_and_allows_official_or_trusted(self) -> None:
        hub = _load_capture_hub()
        created: list[dict[str, object]] = []
        uploaded: list[dict[str, object]] = []
        init_endpoints: list[str] = []

        class _FakeHfApi:
            def __init__(self, *, endpoint: str) -> None:
                init_endpoints.append(endpoint)

            def create_repo(self, **kwargs: object) -> None:
                created.append(dict(kwargs))

            def upload_folder(self, **kwargs: object) -> None:
                uploaded.append(dict(kwargs))

        fake_hf = types.ModuleType("huggingface_hub")
        fake_utils = types.ModuleType("huggingface_hub.utils")
        fake_const = types.ModuleType("huggingface_hub.constants")
        fake_const.HF_HUB_DISABLE_IMPLICIT_TOKEN = False  # type: ignore[attr-defined]
        fake_utils.validate_repo_id = lambda _repo: None  # type: ignore[attr-defined]
        fake_hf.HfApi = _FakeHfApi  # type: ignore[attr-defined]
        fake_hf.snapshot_download = lambda **_kwargs: ""  # type: ignore[attr-defined]

        base_env = {
            k: v
            for k, v in os.environ.items()
            if k not in {"HF_ENDPOINT", "HF_UPLOAD_ENDPOINT", "DOROBOT_HF_TRUSTED_ENDPOINTS", "HF_HUB_DISABLE_IMPLICIT_TOKEN"}
        }
        with tempfile.TemporaryDirectory() as td:
            ds_dir = Path(td) / "dataset"
            (ds_dir / "meta").mkdir(parents=True, exist_ok=True)
            (ds_dir / "meta" / "info.json").write_text("{}", encoding="utf-8")

            # Untrusted push endpoint MUST fail closed and disable implicit tokens before HfApi() is constructed
            with (
                patch.dict(os.environ, {**base_env, "HF_UPLOAD_ENDPOINT": "https://evil.example"}, clear=True),
                patch.dict(
                    sys.modules,
                    {
                        "huggingface_hub": fake_hf,
                        "huggingface_hub.utils": fake_utils,
                        "huggingface_hub.constants": fake_const,
                    },
                ),
            ):
                with self.assertRaises(ValueError) as ctx:
                    hub.run_transfer("push", "owner/dataset", ds_dir)
                self.assertIn("non-official", str(ctx.exception))
                self.assertEqual(os.environ.get("HF_HUB_DISABLE_IMPLICIT_TOKEN"), "1")
                self.assertTrue(fake_const.HF_HUB_DISABLE_IMPLICIT_TOKEN)
                self.assertEqual(init_endpoints, [])

            # Default official endpoint succeeds
            with (
                patch.dict(os.environ, base_env, clear=True),
                patch.dict(
                    sys.modules,
                    {
                        "huggingface_hub": fake_hf,
                        "huggingface_hub.utils": fake_utils,
                        "huggingface_hub.constants": fake_const,
                    },
                ),
            ):
                hub.run_transfer("push", "owner/dataset", ds_dir)
                self.assertEqual(init_endpoints[-1], "https://huggingface.co")
                self.assertEqual(len(created), 1)
                self.assertEqual(len(uploaded), 1)

            # Explicitly allowlisted trusted HTTPS endpoint succeeds
            with (
                patch.dict(
                    os.environ,
                    {
                        **base_env,
                        "HF_UPLOAD_ENDPOINT": "https://hub.internal.example/",
                        "DOROBOT_HF_TRUSTED_ENDPOINTS": "https://hub.internal.example",
                    },
                    clear=True,
                ),
                patch.dict(
                    sys.modules,
                    {
                        "huggingface_hub": fake_hf,
                        "huggingface_hub.utils": fake_utils,
                        "huggingface_hub.constants": fake_const,
                    },
                ),
            ):
                hub.run_transfer("push", "owner/dataset", ds_dir)
                self.assertEqual(init_endpoints[-1], "https://hub.internal.example")

    def test_studio_edge_export_source_has_no_hf_mirror_default_and_passes_token_false(self) -> None:
        src = (WORKBENCH_DIR / "studio_edge_export.py").read_text(encoding="utf-8")
        self.assertNotIn("hf-mirror.com", src)
        self.assertIn("guard_non_official_hf_token()", src)
        self.assertIn("token=False", src)

    def test_lan_http_hf_endpoint_allows_local_prepare_but_blocks_remote_prepare(self) -> None:
        import prepare_vla

        calls: list[dict[str, object]] = []
        fake_hf = types.ModuleType("huggingface_hub")
        fake_const = types.ModuleType("huggingface_hub.constants")
        fake_const.HF_HUB_DISABLE_IMPLICIT_TOKEN = False  # type: ignore[attr-defined]
        fake_hf.snapshot_download = lambda repo_id, **kwargs: (calls.append({"repo_id": repo_id, **kwargs}) or f"/local/{repo_id}")  # type: ignore[attr-defined]

        lan_env = {
            k: v
            for k, v in os.environ.items()
            if k not in {"HF_ENDPOINT", "HF_HUB_DISABLE_IMPLICIT_TOKEN"}
        }
        lan_env["HF_ENDPOINT"] = "http://192.168.1.50:8080"
        with (
            patch.dict(os.environ, lan_env, clear=True),
            patch.dict(sys.modules, {"huggingface_hub": fake_hf, "huggingface_hub.constants": fake_const}),
        ):
            prepare_vla.guard_non_official_hf_token()
            self.assertEqual(os.environ.get("HF_HUB_DISABLE_IMPLICIT_TOKEN"), "1")
            self.assertTrue(fake_const.HF_HUB_DISABLE_IMPLICIT_TOKEN)

            _, vlm = prepare_vla.prepare(include_base=False, local_files_only=True)
            self.assertEqual(vlm, "/local/HuggingFaceTB/SmolVLM2-500M-Video-Instruct")
            self.assertIs(calls[-1]["token"], False)

            with self.assertRaises(ValueError):
                prepare_vla.prepare(include_base=False, local_files_only=False)
            with self.assertRaises(ValueError):
                prepare_vla.resolve_hf_endpoint()


if __name__ == "__main__":
    unittest.main()
