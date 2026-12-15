"""Immutable collection-review requests, separate from public queue telemetry."""
import hashlib
import json
from pathlib import Path
from dataset import atomic_json,json_bytes

LIMIT=16*1024*1024


def _encoded(value):return json.dumps(value,sort_keys=True,separators=(',',':'),ensure_ascii=False,allow_nan=False).encode()


def freeze_release_request(root,request):
    encoded=_encoded(request)
    if len(json_bytes(request))>LIMIT:raise ValueError('Select a smaller group of episodes; this release request exceeds 16 MiB')
    digest=hashlib.sha256(encoded).hexdigest();directory=Path(root)/'dataset-requests';directory.mkdir(parents=True,exist_ok=True)
    path=directory/(digest+'.json')
    if path.exists():
        if hashlib.sha256(_encoded(json.loads(path.read_text(encoding='utf-8')))).hexdigest()!=digest:
            raise ValueError('Stored release request failed its integrity check')
    else:atomic_json(path,request)
    return dict(release_request_sha256=digest,task_id=request['task_id'],release_id=request['release_id'],
        title=request.get('title','Dataset release'),seed=request['seed'],episode_count=len(request['episode_ids']))


def resolve_release_request(config):
    digest=config.get('release_request_sha256')
    if digest is None:return dict(config)
    if not isinstance(digest,str) or len(digest)!=64 or any(c not in '0123456789abcdef' for c in digest):
        raise ValueError('Invalid release request identity')
    path=Path(config['data_root'])/'dataset-requests'/(digest+'.json')
    if path.is_symlink() or not path.is_file() or path.stat().st_size>LIMIT:raise ValueError('Missing or oversized release request')
    request=json.loads(path.read_text(encoding='utf-8'))
    if hashlib.sha256(_encoded(request)).hexdigest()!=digest:raise ValueError('Frozen release request changed after submission')
    if request['release_id']!=config['release_id'] or request['task_id']!=config['task_id']:raise ValueError('Release request identity mismatch')
    return dict(config,**request)


def run_release(config):
    from data_releases import run
    return run(resolve_release_request(config))
