"""Public runtime resources pinned by HF commit, byte count and SHA256.

Standard library only. Status is offline; downloads never load credentials or
start a runtime. Different existing files are preserved for explicit inspection.
"""
import hashlib
import json
import os
from pathlib import Path
import re
from urllib.parse import quote
from urllib.request import Request

from artifact_staging import publish_staging_directory
from local_paths import io_path
from studio_model_download import _distribution, _https, _no_links, _open, _path, _relative, _state


def _asset_relative(value):
    path = _relative(value)
    # A manifest cannot turn a resource download into an arbitrary project write.
    allowed = ((value.startswith('data/g1_workbench/meshes/') and path.suffix.lower() == '.stl')
               or (value.startswith('data/g1_workbench/materials/') and path.suffix.lower() in ('.jpg', '.png', '.hdr'))
               or value == 'data/g1_workbench/scenes/workshop-four-stations-realistic.json'
               or value == '.cache/robot-profiles/g1-23dof/UNITREE-LICENSE')
    if not allowed:
        raise ValueError('Asset destination is outside the runtime resource allowlist')
    reserved = {'CON', 'PRN', 'AUX', 'NUL', *(f'COM{i}' for i in range(1, 10)), *(f'LPT{i}' for i in range(1, 10))}
    if any((part != '.cache' and not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]*', part)) or part.endswith('.')
           or part.split('.')[0].upper() in reserved for part in path.parts):
        raise ValueError('Asset paths must contain portable file names')
    return path


def _catalog(project):
    lexical = io_path(project)
    _no_links(lexical, Path(lexical.anchor))
    root = lexical.resolve(strict=True)
    manifest = json.loads(_path(root, 'data/robotics_assets/manifest.json', strict=True).read_text(encoding='utf-8'))
    if manifest.get('schema') != 'dorobot.studio-robotics-assets.v1':
        raise ValueError('Unsupported runtime asset manifest')
    distribution = _distribution(manifest.get('distribution'))
    if distribution['status'] != 'configured':
        raise ValueError('Runtime asset publication needs a public repository and full immutable revision')
    entries = manifest.get('files')
    if not isinstance(entries, list) or not entries:
        raise ValueError('Runtime asset manifest has no files')
    files = []
    destinations = set()
    for item in entries:
        if not isinstance(item, dict):
            raise ValueError('Runtime asset entries must be objects')
        relative = item.get('path')
        _asset_relative(relative)
        remote = item.get('remote_path')
        expected_remote = ('assets/attribution/UNITREE-BSD-3-Clause.txt'
                           if relative == '.cache/robot-profiles/g1-23dof/UNITREE-LICENSE' else 'assets/' + relative)
        if remote != expected_remote:
            raise ValueError('Runtime asset remote path must match its assets/ destination')
        _relative(remote)
        if relative.casefold() in destinations:
            raise ValueError('Duplicate runtime asset destination')
        destinations.add(relative.casefold())
        if (type(item.get('bytes')) is not int or item['bytes'] <= 0
                or not isinstance(item.get('sha256'), str) or not re.fullmatch(r'[0-9a-f]{64}', item['sha256'])):
            raise ValueError('Every runtime asset needs its positive size and SHA256')
        files.append(dict(relative=relative, remote_path=remote, path=_path(root, relative),
                          bytes=item['bytes'], sha256=item['sha256']))
    return root, distribution, files


def asset_status(project):
    """Verify the declared local resource closure without accessing the network."""
    _, distribution, files = _catalog(project)
    rows = [dict(path=item['relative'], bytes=item['bytes'], sha256=item['sha256'], status=_state(item)) for item in files]
    return dict(distribution=distribution, files=rows, ready=all(row['status'] == 'verified' for row in rows))


def _download(root, item, url, opener):
    _https(url)
    target = _path(root, item['relative'])
    target.parent.mkdir(parents=True, exist_ok=True)
    stage_parent = _path(root, '.cache/robotics-asset-download')
    stage_parent.mkdir(parents=True, exist_ok=True)
    with publish_staging_directory(stage_parent, prefix='.asset-download-') as stage:
        pending = stage / 'payload'
        size = 0
        digest = hashlib.sha256()
        request = Request(url, headers={'Accept': 'application/octet-stream', 'User-Agent': 'dorobot-studio-assets/1'})
        with opener(request, timeout=30) as response, pending.open('xb') as output:
            _https(response.geturl())
            if response.status != 200:
                raise ValueError('HF did not return a complete runtime asset response')
            declared = response.headers.get('Content-Length')
            if declared is not None and (not declared.isdecimal() or int(declared) != item['bytes']):
                raise ValueError('HF response size differs from the runtime asset manifest')
            while True:
                block = response.read(min(1024 * 1024, item['bytes'] - size + 1))
                if not block:
                    break
                size += len(block)
                if size > item['bytes']:
                    raise ValueError('HF stream exceeds the declared runtime asset size')
                digest.update(block)
                output.write(block)
            if size != item['bytes'] or digest.hexdigest() != item['sha256']:
                raise ValueError('Runtime asset size/SHA256 mismatch; existing files were preserved')
        target = _path(root, item['relative'])
        try:
            os.link(pending, target)  # Atomic no-replace publication on Windows/POSIX.
        except FileExistsError:
            if _state(dict(item, path=target)) != 'verified':
                raise ValueError('A different runtime asset appeared; refusing to replace it')


def download_assets(project, *, opener=None):
    """Download missing allowlisted resources and preserve all conflicting files."""
    root, distribution, files = _catalog(project)
    states = [_state(item) for item in files]
    if 'conflict' in states:
        raise ValueError('Existing runtime asset content differs from the manifest; preserving it for inspection')
    downloaded = []
    reused = []
    for item, state in zip(files, states):
        if state == 'verified':
            reused.append(item['relative'])
            continue
        encoded = '/'.join(quote(part, safe='') for part in _relative(item['remote_path']).parts)
        url = f"https://huggingface.co/{distribution['repo_id']}/resolve/{distribution['revision']}/{encoded}"
        _download(root, item, url, opener or _open)
        downloaded.append(item['relative'])
    return dict(**asset_status(root), downloaded=downloaded, reused=reused)


if __name__ == '__main__':
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--project', type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument('--status', action='store_true', help='Verify local resources offline without downloading')
    args = parser.parse_args()
    print(json.dumps(asset_status(args.project) if args.status else download_assets(args.project), indent=2))
