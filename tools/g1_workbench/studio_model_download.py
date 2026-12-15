"""Public HF example weights pinned by commit, byte count and SHA256.

Standard library only. No tokens, cookies, credential files or implicit runtime
startup. Existing different files are preserved and require explicit inspection.
"""
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
from urllib.parse import quote, urlsplit
from urllib.request import HTTPSHandler, HTTPRedirectHandler, ProxyHandler, Request, build_opener

from artifact_staging import publish_staging_directory
from local_paths import confined_path, io_path


def _relative(value):
    if not isinstance(value,str) or not value or any(c in value for c in ('\\',':','\0')):
        raise ValueError('Model paths must be relative portable names')
    path=PurePosixPath(value)
    if path.is_absolute() or '..' in path.parts or value!=path.as_posix():
        raise ValueError('Model path escapes the examples directory')
    return path


def _no_links(path,root):
    cursor=path
    while True:
        if cursor.is_symlink() or cursor.is_junction():raise ValueError('Linked model path is unsupported')
        if cursor==root or cursor.parent==cursor:break
        cursor=cursor.parent


def _path(root,relative,*,strict=False):
    relative=_relative(relative)
    lexical=io_path(root.joinpath(*relative.parts))
    _no_links(lexical,root)
    return confined_path(lexical,root,strict=strict)


def _distribution(value):
    if not isinstance(value,dict) or value.get('provider')!='huggingface':
        raise ValueError('Example model distribution must declare provider huggingface')
    repo=value.get('repo_id');revision=value.get('revision')
    if repo is not None and (not isinstance(repo,str) or not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]{0,95}/[A-Za-z0-9][A-Za-z0-9_.-]{0,95}',repo)):
        raise ValueError('HF repo_id must be an explicit public owner/repository')
    if revision is not None and (not isinstance(revision,str) or not re.fullmatch(r'[0-9a-fA-F]{40}',revision)):
        raise ValueError('HF revision must be a full 40-hex commit; floating revisions are rejected')
    return dict(provider='huggingface',repo_id=repo,revision=revision.lower() if revision else None,
                status='configured' if repo and revision else 'pending')


def _catalog(project,only):
    lexical=io_path(project);_no_links(lexical,Path(lexical.anchor))
    root=lexical.resolve(strict=True)
    manifest_path=_path(root,'data/robotics_examples/manifest.json',strict=True)
    manifest=json.loads(manifest_path.read_text(encoding='utf-8'))
    if manifest.get('schema')!='dorobot.studio-robotics-examples.v1':raise ValueError('Unsupported example model manifest')
    distribution=_distribution(manifest.get('distribution',dict(provider='huggingface',repo_id=None,revision=None)))
    examples=manifest.get('examples')
    if not isinstance(examples,list) or not examples:raise ValueError('Example model manifest has no examples')
    files=[];ids=set()
    for entry in examples:
        if not isinstance(entry,dict):raise ValueError('Example entries must be objects')
        model_id=entry.get('id')
        if (not isinstance(model_id,str) or not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_-]{0,79}',model_id) or model_id in ids):
            raise ValueError('Invalid or duplicate example model ID')
        ids.add(model_id)
        if not isinstance(entry.get('files'),dict):raise ValueError('Example files must be a declared checksum mapping')
        for name,expected in entry['files'].items():
            _relative(name)
            if not name.endswith('.safetensors'):continue
            if (not isinstance(expected,dict) or type(expected.get('bytes')) is not int or expected['bytes']<=0
                    or not isinstance(expected.get('sha256'),str) or not re.fullmatch(r'[0-9a-f]{64}',expected['sha256'])):
                raise ValueError('Every model weight needs its positive size and SHA256')
            relative=f'data/robotics_examples/{model_id}/{name}'
            path=_path(root,relative)
            if only is None or only==model_id:
                files.append(dict(model_id=model_id,name=name,relative=relative,path=path,bytes=expected['bytes'],sha256=expected['sha256']))
    if only is not None and only not in ids:raise ValueError('Unknown example model ID: '+only)
    if not files:raise ValueError('Selected examples contain no declared weights')
    return root,distribution,files


def _state(item):
    path=item['path']
    if not path.exists():return 'missing'
    if not path.is_file() or path.stat().st_size!=item['bytes']:return 'conflict'
    with path.open('rb') as stream:digest=hashlib.file_digest(stream,'sha256').hexdigest()
    return 'verified' if digest==item['sha256'] else 'conflict'


def model_status(project,*,only=None):
    _,distribution,files=_catalog(project,only)
    rows=[dict(model_id=item['model_id'],path=item['relative'],bytes=item['bytes'],sha256=item['sha256'],status=_state(item)) for item in files]
    return dict(distribution=distribution,files=rows,ready=all(item['status']=='verified' for item in rows),
                message='HF model publication is pending configuration; no default repository or floating revision is used' if distribution['status']=='pending' else 'Public HF weights are locked to one immutable commit')


def _https(url):
    parts=urlsplit(url)
    if parts.scheme!='https' or not parts.hostname or parts.username is not None or parts.password is not None:
        raise ValueError('Model downloads and redirects require HTTPS without credentials')


class _HttpsRedirect(HTTPRedirectHandler):
    def redirect_request(self,req,fp,code,msg,headers,newurl):
        _https(newurl)
        return super().redirect_request(req,fp,code,msg,headers,newurl)


def _open(request,*,timeout):
    # Public downloads never load HF credentials/cookies. Standard proxy
    # configuration is honored without recording proxy URLs or credentials.
    return build_opener(ProxyHandler(),HTTPSHandler(),_HttpsRedirect()).open(request,timeout=timeout)


def _download(root,item,url,opener):
    _https(url)
    target=_path(root,item['relative'])
    target.parent.mkdir(parents=True,exist_ok=True)
    stage_parent=_path(root,'.cache/robotics-model-download')
    stage_parent.mkdir(parents=True,exist_ok=True)
    with publish_staging_directory(stage_parent,prefix='.model-download-') as stage:
        pending=stage/'payload.safetensors';size=0;digest=hashlib.sha256()
        request=Request(url,headers={'Accept':'application/octet-stream','User-Agent':'dorobot-studio-example-models/1'})
        with opener(request,timeout=30) as response,pending.open('xb') as output:
            _https(response.geturl())
            if response.status!=200:raise ValueError('HF did not return a complete model response')
            declared=response.headers.get('Content-Length')
            if declared is not None and (not declared.isdecimal() or int(declared)!=item['bytes']):
                raise ValueError('HF response size differs from the model manifest')
            while True:
                block=response.read(min(1024*1024,item['bytes']-size+1))
                if not block:break
                size+=len(block)
                if size>item['bytes']:raise ValueError('HF stream exceeds the declared model size')
                digest.update(block);output.write(block)
            if size!=item['bytes'] or digest.hexdigest()!=item['sha256']:
                raise ValueError('HF model size/SHA256 mismatch; existing files were preserved')
        target=_path(root,item['relative'])
        try:os.link(pending,target)  # Atomic no-replace publication on Windows/POSIX.
        except FileExistsError:
            if _state(dict(item,path=target))!='verified':raise ValueError('A different model file appeared; refusing to replace it')


def download_models(project,*,only=None,opener=None):
    root,distribution,files=_catalog(project,only)
    states=[_state(item) for item in files]
    if 'conflict' in states:raise ValueError('Existing model content differs from the manifest; preserving it for explicit inspection')
    if 'missing' in states and distribution['status']!='configured':
        raise ValueError('HF model publication is in progress: repo_id/revision are not configured; no download was started')
    downloaded=[];reused=[]
    endpoint=(os.environ.get('HF_ENDPOINT') or 'https://huggingface.co').strip().rstrip('/')
    _https(endpoint)
    for item,state in zip(files,states):
        if state=='verified':reused.append(item['relative']);continue
        name=f"{item['model_id']}/{item['name']}"
        encoded='/'.join(quote(part,safe='') for part in _relative(name).parts)
        url=f"{endpoint}/{distribution['repo_id']}/resolve/{distribution['revision']}/{encoded}"
        _download(root,item,url,opener or _open);downloaded.append(item['relative'])
    return dict(**model_status(root,only=only),downloaded=downloaded,reused=reused)
