#!/usr/bin/env python3
"""Explicit Hub transfers. Credentials use the normal Hugging Face login store."""
import argparse
import os
import sys
from pathlib import Path
from urllib.parse import urlsplit

OFFICIAL_HF_ENDPOINT = "https://huggingface.co"


def _validate_https_endpoint(raw_url: str, *, label: str) -> str:
    url = raw_url.strip().rstrip("/")
    parts = urlsplit(url)
    if parts.scheme != "https" or not parts.hostname or parts.username is not None or parts.password is not None:
        raise ValueError(f"{label} must be an HTTPS URL without embedded credentials: {raw_url!r}")
    return url


def _trusted_endpoints() -> set[str]:
    raw = os.environ.get("DOROBOT_HF_TRUSTED_ENDPOINTS", "")
    trusted: set[str] = set()
    for item in raw.split(","):
        candidate = item.strip()
        if candidate:
            trusted.add(_validate_https_endpoint(candidate, label="DOROBOT_HF_TRUSTED_ENDPOINTS").lower())
    return trusted


def is_official_hf_endpoint(url: str) -> bool:
    parts = urlsplit(url.strip())
    if parts.scheme != "https" or parts.username is not None or parts.password is not None:
        return False
    host = (parts.hostname or "").lower()
    if host == "huggingface.co" and parts.port in (None, 443):
        return True
    return url.strip().rstrip("/").lower() in _trusted_endpoints()


def resolve_pull_endpoint() -> str:
    explicit = os.environ.get("HF_ENDPOINT", "").strip()
    if explicit:
        return _validate_https_endpoint(explicit, label="HF_ENDPOINT")
    return OFFICIAL_HF_ENDPOINT


def resolve_push_endpoint() -> str:
    explicit = os.environ.get("HF_UPLOAD_ENDPOINT", "").strip()
    if explicit:
        return _validate_https_endpoint(explicit, label="HF_UPLOAD_ENDPOINT")
    return OFFICIAL_HF_ENDPOINT


def _disable_implicit_hf_token() -> None:
    # Setting HF_HUB_DISABLE_IMPLICIT_TOKEN applies process-wide for the remainder of the process.
    os.environ["HF_HUB_DISABLE_IMPLICIT_TOKEN"] = "1"
    hf_constants = sys.modules.get("huggingface_hub.constants")
    if hf_constants is not None and hasattr(hf_constants, "HF_HUB_DISABLE_IMPLICIT_TOKEN"):
        hf_constants.HF_HUB_DISABLE_IMPLICIT_TOKEN = True  # type: ignore[attr-defined]


def run_transfer(mode: str, repo: str, path: Path) -> None:
    if mode == "pull":
        endpoint = resolve_pull_endpoint()
        official = is_official_hf_endpoint(endpoint)
        if not official:
            _disable_implicit_hf_token()
    else:
        endpoint = resolve_push_endpoint()
        official = is_official_hf_endpoint(endpoint)
        if not official:
            _disable_implicit_hf_token()
            raise ValueError(
                f"Refusing to push dataset to non-official HF_UPLOAD_ENDPOINT ({endpoint!r}): "
                "write tokens are only sent to https://huggingface.co or endpoints explicitly listed in "
                "DOROBOT_HF_TRUSTED_ENDPOINTS."
            )

    from huggingface_hub import HfApi, snapshot_download
    from huggingface_hub.utils import validate_repo_id

    validate_repo_id(repo)
    if mode == "pull":
        if path.exists() and any(path.iterdir()):
            raise ValueError("Download destination must be empty")
        kwargs = {"repo_id": repo, "repo_type": "dataset", "local_dir": path, "endpoint": endpoint}
        if not official:
            kwargs["token"] = False
        try:
            snapshot_download(**kwargs)
        except Exception as exc:
            if not official:
                raise RuntimeError(
                    f"Download of {repo!r} from non-official HF_ENDPOINT ({endpoint}) failed: {exc}. "
                    "Credentials are disabled on non-official endpoints to prevent token leakage; "
                    "use https://huggingface.co (unset HF_ENDPOINT) for private datasets."
                ) from exc
            raise
        if not (path / "meta/info.json").is_file():
            raise ValueError("Downloaded repository is not a LeRobot dataset")
    else:
        if not (path / "meta/info.json").is_file():
            raise ValueError("Upload source is not a LeRobot dataset")
        # Always push datasets to official HuggingFace Hub (or explicitly trusted HTTPS upload endpoint).
        api = HfApi(endpoint=endpoint)
        api.create_repo(repo_id=repo, repo_type="dataset", private=True, exist_ok=True)
        api.upload_folder(
            repo_id=repo,
            repo_type="dataset",
            folder_path=path,
            ignore_patterns=[".staging/**", ".cache/**", "*.tmp", ".dorobot-writer.lock", "meta/.dorobot-commit*"],
            commit_message="Upload dataset from DoRobot Studio",
        )


def main():
    p = argparse.ArgumentParser()
    p.add_argument("mode", choices=["pull", "push"])
    p.add_argument("repo")
    p.add_argument("path", type=Path)
    a = p.parse_args()
    run_transfer(a.mode, a.repo, a.path)


if __name__ == "__main__":
    main()
