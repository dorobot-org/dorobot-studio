"""Explicit, pinned upstream downloads. Called during setup, never on the UI thread."""
import os
import sys
from urllib.parse import urlsplit

from assets import ROOT

OFFICIAL_HF_ENDPOINT = 'https://huggingface.co'
BASE_REV = '5e8d12a6e2975b0e5e5fce7c8caf47c371d257b6'
VLM_REV = '4cde9d208e19519c36917aa170fffc7e381aa0ad'


def _validate_https_endpoint(raw_url):
    url = raw_url.strip().rstrip('/')
    parts = urlsplit(url)
    if parts.scheme != 'https' or not parts.hostname or parts.username is not None or parts.password is not None:
        raise ValueError(f'HF_ENDPOINT must be an HTTPS URL without embedded credentials: {raw_url!r}')
    return url


def _is_official_hf_endpoint(url):
    parts = urlsplit(url.strip())
    if parts.scheme != 'https' or parts.username is not None or parts.password is not None:
        return False
    host = (parts.hostname or '').lower()
    if host == 'huggingface.co' and parts.port in (None, 443):
        return True
    trusted = {
        _validate_https_endpoint(item).lower()
        for item in os.environ.get('DOROBOT_HF_TRUSTED_ENDPOINTS', '').split(',')
        if item.strip()
    }
    return url.strip().rstrip('/').lower() in trusted


def resolve_hf_endpoint():
    explicit = os.environ.get('HF_ENDPOINT', '').strip()
    if explicit:
        return _validate_https_endpoint(explicit)
    return OFFICIAL_HF_ENDPOINT


def guard_non_official_hf_token(endpoint=None):
    if endpoint is not None:
        active = endpoint
    else:
        active = os.environ.get('HF_ENDPOINT', '').strip() or OFFICIAL_HF_ENDPOINT
    if not _is_official_hf_endpoint(active):
        # Disabling implicit tokens applies process-wide for the remainder of the process.
        os.environ['HF_HUB_DISABLE_IMPLICIT_TOKEN'] = '1'
        hf_constants = sys.modules.get('huggingface_hub.constants')
        if hf_constants is not None and hasattr(hf_constants, 'HF_HUB_DISABLE_IMPLICIT_TOKEN'):
            hf_constants.HF_HUB_DISABLE_IMPLICIT_TOKEN = True  # type: ignore[attr-defined]
    return active


def prepare(include_base=True, local_files_only=False):
    # Resolve endpoint at call time without mutating process-wide HF_ENDPOINT.
    guard_non_official_hf_token()
    if local_files_only:
        try:
            endpoint = resolve_hf_endpoint()
        except ValueError:
            endpoint = OFFICIAL_HF_ENDPOINT
    else:
        endpoint = resolve_hf_endpoint()
    cache_dir = str(_hf_cache_dir())
    from huggingface_hub import snapshot_download

    # Pinned public repositories never need a Hugging Face token (token=False unconditionally).
    try:
        base = (
            snapshot_download(
                'lerobot/smolvla_base',
                revision=BASE_REV,
                allow_patterns=['*.json', '*.safetensors'],
                local_files_only=local_files_only,
                endpoint=endpoint,
                token=False,
                cache_dir=cache_dir,
            )
            if include_base
            else None
        )
        vlm = snapshot_download(
            'HuggingFaceTB/SmolVLM2-500M-Video-Instruct',
            revision=VLM_REV,
            allow_patterns=['*.json', '*.txt', '*.model', '*.jinja'],
            local_files_only=local_files_only,
            endpoint=endpoint,
            token=False,
            cache_dir=cache_dir,
        )
        return base, vlm
    except Exception as exc:
        if not local_files_only and _is_official_hf_endpoint(endpoint):
            raise RuntimeError(
                f'Failed to download pinned public SmolVLA/SmolVLM2 assets from {endpoint}: {exc}. '
                'If huggingface.co is slow or unreachable in your network, set '
                'HF_ENDPOINT=https://hf-mirror.com before launching.'
            ) from exc
        raise


def _hf_cache_dir():
    explicit = os.environ.get('HF_HOME', '').strip()
    if explicit:
        from pathlib import Path
        return Path(explicit) / 'hub'
    return ROOT / '.cache/huggingface/hub'


if __name__ == '__main__':
    print(prepare())
