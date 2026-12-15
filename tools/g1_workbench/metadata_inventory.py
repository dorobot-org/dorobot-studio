"""Read-only metadata I/O off the simulation/control owner.

There is one worker and one coalesced refresh flag, never a request queue. A
published snapshot is deeply immutable but JSON serializable; get_snapshot is a
short in-memory pointer read. A failed read retains all three prior collections
and exposes its error instead of publishing an empty/partial replacement.
"""
from dataclasses import dataclass,replace,field
from copy import deepcopy
import json
import math
import os
from pathlib import Path
import threading
import time

from dataset import Store
from environment_catalog import normalize_environment_contract,normalize_recorded_environment_contract
from jobs import read_job_history
from publication_encoding import encode_metadata_members

PERMISSION_RETRY_SECONDS=.2
PERMISSION_MAX_ATTEMPTS=6


class FrozenDict(dict):
    """Immutable JSON object; dict subclass keeps the standard JSON encoder fast."""
    def _immutable(self,*args,**kwargs):raise TypeError('Metadata snapshots are immutable')
    __setitem__=__delitem__=clear=pop=popitem=setdefault=update=__ior__=_immutable
    def __deepcopy__(self,memo):return self


def freeze(value):
    if isinstance(value,dict):return FrozenDict((key,freeze(item)) for key,item in value.items())
    if isinstance(value,(list,tuple)):return tuple(freeze(item) for item in value)
    return value


def thaw(value):
    """Detach a published JSON value for a consumer requiring mutable containers."""
    if isinstance(value,dict):return {key:thaw(item) for key,item in value.items()}
    if isinstance(value,(list,tuple)):return [thaw(item) for item in value]
    return value


class CatalogueReads:
    """Worker-local row history. Permanent denials survive ordinary refreshes."""
    def __init__(self):
        self.denied={}
        self.previous={}
        self.issues=[]

    def begin(self,*,retry_denied=False,published=()):
        self.issues=[]
        if retry_denied:self.denied.clear()
        else:
            for key in published:self.denied.pop(str(key),None)

    def rows(self,section,path,read,*,identifier=None,optional=False,fallback=None,_history_memo=None):
        from robot_profiles import resource_issue
        key=(section,str(path));denial=self.denied.get(str(path))
        if denial is None:
            try:
                deadline=time.monotonic()+PERMISSION_RETRY_SECONDS
                for attempt in range(PERMISSION_MAX_ATTEMPTS):
                    try:
                        values=read()
                        break
                    except OSError as conflict:
                        remaining=deadline-time.monotonic()
                        if getattr(conflict,'winerror',None) not in (32,33) or attempt+1==PERMISSION_MAX_ATTEMPTS or remaining<=0:raise
                        time.sleep(min(.01*(attempt+1),remaining))
                        if time.monotonic()>=deadline:raise
                if identifier is not None:json.dumps(values,allow_nan=False)
                self.previous[key]=deepcopy(values,_history_memo)
                return values
            except FileNotFoundError as error:
                if optional:
                    self.previous.pop(key,None);return []
                issue=resource_issue(error,identifier or section)
            except (OSError,ValueError,KeyError,TypeError,AttributeError) as error:
                issue=resource_issue(error,identifier or section)
                if isinstance(error,PermissionError) and getattr(error,'winerror',None) not in (32,33):self.denied[str(path)]=issue
        else:issue=denial
        issue=dict(issue,collection=section,resource_id=identifier or section)
        if not issue.get('path'):issue['path']=str(path)
        self.issues.append(issue)
        previous=self.previous.get(key,[])
        rows=previous or ([fallback] if fallback is not None else [])
        # Episode file/collection histories may share copied children. Never
        # expose those retained objects through a mutable stale fallback.
        if _history_memo is not None:rows=deepcopy(rows)
        return [dict(item,status='unavailable',available=False,enabled=False,compatible=False,
            stale=bool(previous) and (item.get('status')!='unavailable' or bool(item.get('stale'))),
            reason=issue['message'],reason_en=issue['message'],error=issue['message'],issue=issue) for item in rows]

    def collection(self,section,directory,read,*,optional=False,_history_memo=None):
        return self.rows(section,directory,lambda:read(directory),optional=optional,_history_memo=_history_memo)

    def children(self,directory,*,folders=False,suffix=None):
        # scandir reports errors on the containing directory; glob may hide them.
        with os.scandir(directory) as entries:
            paths=[]
            for entry in entries:
                if entry.name.startswith('.') or suffix is not None and not entry.name.endswith(suffix):continue
                if entry.is_symlink() or os.name=='nt' and entry.is_junction():
                    self.issues.append(dict(code='linked_resource',collection=directory.name,resource_id=entry.name,path=entry.path,
                        message='Linked catalogue resources are not traversed',errno=None,winerror=None))
                    continue
                if entry.is_dir(follow_symlinks=False) if folders else entry.is_file(follow_symlinks=False):
                    paths.append(Path(entry.path))
            return sorted(paths)


def read_metadata(root,*,role=None,scan=None,legacy=False):
    """Reuse Store's readers without its directory-creating constructor."""
    root=Path(root)
    if scan is not None:
        from workflow_resources import read_resources
        if role=='showcase':return dict(tasks=[],episodes=[],jobs=[],workflow={})
        def tasks(directory):
            result=[]
            for path in scan.children(directory,suffix='.json'):
                def load_task():
                    item=json.loads(path.read_text(encoding='utf8'))
                    if item['id']!=path.stem:raise ValueError('Task identity differs from its file')
                    item['environment_contract']=normalize_recorded_environment_contract(item.get('environment_contract'),root)
                    return [item]
                result+=scan.rows('tasks',path,load_task,identifier=path.stem,fallback={'id':path.stem,'title':path.stem})
            return result
        def episodes(directory):
            result=[]
            for folder in scan.children(directory,folders=True):
                path=folder/'episode.json'
                def load_episode():
                    item=json.loads(path.read_text(encoding='utf8'))
                    if item['id']!=folder.name or not isinstance(item['task']['id'],str):raise ValueError('Invalid episode identity')
                    return [item]
                result+=scan.rows('episodes',path,load_episode,identifier=folder.name,optional=True,fallback={'id':folder.name},_history_memo=episode_memo)
            return result
        task_rows=[] if role=='rl' else scan.collection('tasks',root/'tasks',tasks)
        # This reader only concatenates freshly parsed, unchanged episode rows.
        # Reuse their history copies for the containing collection, then release
        # the memo before any resource reader can mutate the returned metadata.
        episode_memo={}
        try:episode_rows=[] if role=='rl' else scan.collection('episodes',root/'episodes',episodes,_history_memo=episode_memo)
        finally:episode_memo.clear()
        jobs=read_job_history(root/'jobs',strict=True,scan=scan,role=role)
        workflow=read_resources(root,task_rows,episode_rows,jobs,scan=scan,role=role,legacy=legacy)
        return dict(tasks=task_rows,episodes=episode_rows,jobs=jobs,workflow=workflow)
    if not root.is_dir():raise FileNotFoundError(f'Metadata directory does not exist: {root}')
    for name in ('tasks','episodes','jobs'):
        if not (root/name).is_dir():raise FileNotFoundError(f'Metadata collection directory does not exist: {root/name}')
    store=Store.__new__(Store);store.root=root;store.active=None
    tasks=store.tasks();episodes=store.episodes();jobs=read_job_history(root/'jobs',strict=True)
    normalized={}
    for task in tasks:
        # Equal task contracts share one validation per scan. No content or
        # legacy recording is rewritten by this in-memory normalization.
        source=task.get('environment_contract')
        key=None if source is None else tuple(sorted(source.items())) if isinstance(source,dict) else repr(source)
        if key not in normalized:normalized[key]=normalize_recorded_environment_contract(source,root)
        task['environment_contract']=dict(normalized[key])
    from workflow_resources import read_resources
    return dict(tasks=tasks,episodes=episodes,jobs=jobs,workflow=read_resources(root,tasks,episodes,jobs))


@dataclass(frozen=True)
class InventorySnapshot:
    tasks:tuple=()
    episodes:tuple=()
    jobs:tuple=()
    workflow:dict=field(default_factory=lambda:freeze({}))
    modules:tuple|None=None
    ready:bool=False
    revision:int=0
    generation:int=0
    updated_at:float|None=None
    error:str|None=None
    failed_at:float|None=None
    issues:tuple=()
    _encoded_metadata:object=field(default=None,repr=False,compare=False)


class MetadataInventory:
    def __init__(self,root,*,refresh_interval=.5,reader=None,scan=None):
        if isinstance(refresh_interval,bool) or not isinstance(refresh_interval,(int,float)) or not math.isfinite(refresh_interval) or refresh_interval<=0:
            raise ValueError('Metadata refresh interval must be finite and positive')
        self.root=Path(root);self.refresh_interval=float(refresh_interval);self._reader=reader or read_metadata
        self.scan=scan
        self._retry_denied=False
        self._published=set()
        self._root_denial=None
        self._condition=threading.Condition();self._closed=False
        self._refresh_requested=True;self._requested_generation=1;self._snapshot=InventorySnapshot()
        self._thread=threading.Thread(target=self._run,name='g1-metadata-inventory',daemon=True)
        self._thread.start()

    def request_refresh(self,*,retry_denied=False,published=()):
        """Return a generation to optionally await; requests coalesce into one read."""
        with self._condition:
            if self._closed:return None
            self._retry_denied|=retry_denied
            self._published.update(published)
            self._requested_generation+=1;self._refresh_requested=True;self._condition.notify_all()
            return self._requested_generation

    def get_snapshot(self):
        with self._condition:return self._snapshot

    def wait_ready(self,timeout=None,*,generation=None):
        """Startup-only wait; a failed/stale refresh never satisfies a newer generation."""
        with self._condition:
            return self._condition.wait_for(lambda:self._closed or (self._snapshot.ready and (generation is None or self._snapshot.generation>=generation)),timeout) and not self._closed

    def close(self,timeout=1.):
        """Bounded shutdown; a blocked filesystem reader is a visible False result."""
        with self._condition:self._closed=True;self._condition.notify_all()
        if threading.current_thread() is self._thread:return False
        self._thread.join(timeout)
        return not self._thread.is_alive()

    def _read_with_permission_retry(self):
        """Worker-only grace for Windows replace/share-lock races.

        Do not publish an error between attempts. A 200 ms deadline and six
        attempts bound the retry budget; a slow read consumes that budget too.
        All other exceptions immediately follow the normal visible-error path.
        The condition releases its lock while waiting, so owners never wait on
        retry I/O, and close() can interrupt the short backoff immediately.
        """
        deadline=time.monotonic()+PERMISSION_RETRY_SECONDS
        for attempt in range(PERMISSION_MAX_ATTEMPTS):
            try:return self._reader(self.root)
            except OSError as failure:
                if getattr(failure,'winerror',None) not in (32,33):raise
                remaining=deadline-time.monotonic()
                if attempt+1==PERMISSION_MAX_ATTEMPTS or remaining<=0:raise
                with self._condition:
                    self._condition.wait_for(lambda:self._closed,min(.01*(attempt+1),remaining))
                    if self._closed or time.monotonic()>=deadline:raise

    def _run(self):
        while True:
            with self._condition:
                if not self._refresh_requested and not self._closed:self._condition.wait_for(lambda:self._closed or self._refresh_requested,self.refresh_interval)
                if self._closed:return
                self._refresh_requested=False;generation=self._requested_generation
                retry_denied=self._retry_denied;self._retry_denied=False
                published=self._published;self._published=set()
                if self._root_denial and not retry_denied:continue
            try:
                if retry_denied:self._root_denial=None
                if self.scan is not None:self.scan.begin(retry_denied=retry_denied,published=published)
                raw=self._read_with_permission_retry()
                values={key:freeze(raw[key]) for key in ('tasks','episodes','jobs')}
                if any(not isinstance(value,tuple) for value in values.values()):raise ValueError('Metadata collections must be lists or tuples')
                values['workflow']=freeze(raw.get('workflow',{}))
                values['issues']=freeze(raw.get('issues',[]))
                values['modules']=freeze(raw['modules']) if 'modules' in raw else None
                if values['modules'] is not None and not isinstance(values['modules'],tuple):raise ValueError('Module inventory must be a list or tuple')
                values['_encoded_metadata']=encode_metadata_members(values)
                error=None
            except Exception as failure:
                error=f'{type(failure).__name__}: {failure}'[:2048]
                if isinstance(failure,PermissionError) and getattr(failure,'winerror',None) not in (32,33):
                    self._root_denial=error
            with self._condition:
                if self._closed:return
                previous=self._snapshot
                if error is None:
                    self._snapshot=InventorySnapshot(**values,ready=True,revision=previous.revision+1,generation=generation,updated_at=time.time())
                else:
                    self._snapshot=replace(previous,error=error,failed_at=time.time(),revision=previous.revision+1)
                self._condition.notify_all()
