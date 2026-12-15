from native_ppo_profiles import PPO_RUNNERS,binding
"""Independent business owners behind one canonical loopback service.

The old /api entry remains the manipulation owner. New roots have separate
queues, clocks, camera ownership, storage and job queues. Legacy RL evidence is
listed read-only; selecting it never moves or rewrites a previous run.
"""
from pathlib import Path
import threading
import time
import uuid

WORKSPACES=('manipulation','rl','showcase')


def workspace_info(role):
    if role not in WORKSPACES:raise ValueError('Unknown business workspace')
    profiles=[]
    if role=='manipulation':
        from robot_profiles import G1_ID,G1_23_ID,UR3_ID,UR3_HAND_E_ID
        profiles=[G1_ID,G1_23_ID,UR3_ID,UR3_HAND_E_ID]
    elif role=='rl':profiles=['zealot-g1-reference25',*PPO_RUNNERS]
    return dict(id=role,independent_session=True,
        capabilities=dict(training=role!='showcase',capture=role=='manipulation',
            model_execution=role!='showcase',scene_browsing=True),
        robot_profiles=profiles)


def guard_command(role,op,payload):
    """Check both external requests and commands composed by another adapter."""
    if role in WORKSPACES and op=='metadata/recheck' and not payload:return payload
    if role=='showcase':
        if op not in ('view','scene/load'):raise ValueError('The example scene is for rendering only; choose RL or Manipulation for this operation')
    elif role=='rl':
        allowed=op in ('view','scene/load','home','pause','run','job/cancel','replay','replay/seek','replay/step','replay/speed')
        allowed=allowed or op.startswith(('module/','workflow/model/'))
        allowed=allowed or op in ('workflow/batch/create','workflow/batch/control','workflow/report/observe','job/start')
        if not allowed:raise ValueError('This operation belongs to Manipulation, not the flat-ground RL workspace')
        if op in ('job/start','workflow/batch/create'):
            kind=payload.get('kind')
            if kind not in ('locomotion_train','locomotion_test','task_package'):
                raise ValueError('RL accepts locomotion training and testing only')
            if kind.startswith('locomotion'):
                config=payload.get('config',{})
                if config.get('backend') not in (None,'zealot-nexus'):
                    raise ValueError('Choose the native Zealot flat-ground recipe in this workspace')
                config=dict(config,backend='zealot-nexus');payload=dict(payload,config=config)
                from native_profiles import profile
                profile(config.get('profile'))
    elif role=='manipulation':
        if op in ('job/start','workflow/batch/create') and str(payload.get('kind','')).startswith('locomotion_'):
            raise ValueError('Choose the RL root tab for locomotion training and testing')
    else:raise ValueError('Unknown business workspace')
    return payload


def guard_runner(role,runner):
    if role=='rl' and runner not in ('zealot-g1-reference25',*PPO_RUNNERS):
        raise ValueError('This RL workspace requires the flat-ground Zealot G1 model contract')
    if role=='manipulation' and runner in ('g1-locomotion','zealot-g1-reference25',*PPO_RUNNERS):
        raise ValueError('Choose the RL root tab to load a locomotion model')
    if role=='showcase':raise ValueError('The example scene does not execute models')


def read_workspace_metadata(root,role,legacy_root=None,*,scan=None):
    from metadata_inventory import read_metadata,CatalogueReads
    scan=scan if scan is not None else CatalogueReads()
    result=read_metadata(root,role=role,scan=scan)
    if role=='showcase':
        result.update(tasks=[],episodes=[],jobs=[],workflow={},issues=[]);return result
    if role=='rl':
        result['tasks']=[];result['episodes']=[]
        if legacy_root is not None:
            legacy=read_legacy_rl_metadata(legacy_root,scan=scan)
            ids={j['id'] for j in result['jobs']}
            result['jobs'] += [dict(j,read_only=True,legacy_origin=True) for j in legacy['jobs']
                if j.get('kind','').startswith('locomotion_') and j['id'] not in ids]
            models=result['workflow'].setdefault('models',[]);ids={m['id'] for m in models}
            models += [dict(m,read_only=True,legacy_origin=True) for m in legacy['workflow'].get('models',[])
                if m.get('family')=='rl' and m['id'] not in ids]
        for model in result['workflow'].get('models',[]):
            if model.get('status')!='unavailable' and model.get('runner') not in ('zealot-g1-reference25',*PPO_RUNNERS):
                model.update(status='unavailable',compatible=False,reason='Historical controller contract; retained read-only, requires a separately validated import')
    else:
        result['jobs']=[j for j in result['jobs'] if not j.get('kind','').startswith('locomotion_')]
        result['workflow']['models']=[m for m in result['workflow'].get('models',[]) if m.get('family')=='vla' or m.get('status')=='unavailable']
        from robot_profiles import catalogue
        result['workflow']['robot_profiles']=catalogue(scan)
        from workcell_catalog import catalogue as workstations
        result['workflow']['workstations']=workstations(scan)
    result['issues']=scan.issues
    return result


def read_legacy_rl_metadata(root,*,scan=None):
    """Do not scan manipulation episodes or data releases for an RL tab."""
    from metadata_inventory import read_metadata,CatalogueReads
    return read_metadata(root,role='rl',scan=scan if scan is not None else CatalogueReads(),legacy=True)


class WorkspaceConflict(ValueError):
    """The requested operation needs a loaded workspace."""


class UnloadedWorkspace:
    def __init__(self,sessions,role,error,selection=None,failed_state=None):
        from robot_profiles import resource_issue,unavailable_profile
        self.sessions=sessions;self.role=role;self.lock=threading.Lock();self.images={}
        selection=selection or {}
        startup=(failed_state or {}).get('startup',{})
        robot=startup.get('requested_robot_profile_id') or getattr(error,'requested_robot_profile_id',None) or selection.get('robot_profile_id')
        scene=startup.get('requested_environment_id') or getattr(error,'requested_environment_id',None) or selection.get('id')
        issue=startup.get('error_detail') or getattr(error,'issue',None) or resource_issue(error,robot or role)
        workspace=workspace_info(role)
        workflow=dict(schema='dorobot.workflow-workspace.v1',selected_robot_profile_id=None,selected_workstation_id=None)
        if role=='manipulation':
            from workcell_catalog import catalogue
            from robot_profiles import catalogue as profiles
            scan=sessions.reads[role]
            if robot and issue['resource_id']==robot and issue['code']=='access_denied':
                scan.denied[robot]=issue
            workflow['robot_profiles']=profiles(scan)
            if robot and issue['resource_id']==robot:
                workflow['robot_profiles']=[unavailable_profile(robot,issue) if row['id']==robot else row for row in workflow['robot_profiles']]
            workflow['workstations']=catalogue(scan)
        operation=selection.get('operation') or (failed_state or {}).get('scene_operation')
        if operation:operation=dict(operation,phase='failed',error=issue['message'],finished=time.time())
        self.snapshot=dict(sessions.identity,data_root=str(sessions.workspace_root(role)),phase='unloaded',workspace=workspace,
            error=issue['message'],startup=dict(phase='blocked',error=issue,requested_robot_profile_id=robot,requested_environment_id=scene),
            workflow=workflow,scene_operation=operation,scene_load_allowed=True,scene_load_blocked_reason='')

    def request(self,op,payload):
        if op=='workflow/setup' and self.role=='manipulation':
            from workcell_catalog import resolve
            from scene_profiles import DEFAULT_SENSOR_PROFILE
            if set(payload)!={'robot_profile_id','workstation_id'}:raise ValueError('Choose a robot configuration and workbench')
            cell=resolve(payload['workstation_id'],payload['robot_profile_id'])
            if not cell['available']:raise ValueError(cell['reason'])
            selection=dict(id=cell['environment_id'],observation_profile=DEFAULT_SENSOR_PROFILE,robot_profile_id=payload['robot_profile_id'])
        elif op=='scene/load':
            selection=dict(payload)
            required={'id','robot_profile_id'} if self.role=='manipulation' else {'id'}
            allowed=required|({'observation_profile'} if self.role=='manipulation' else set())
            if not required<=selection.keys() or selection.keys()-allowed:raise ValueError('Select an explicit scene and robot for this workspace')
        else:raise WorkspaceConflict(self.snapshot['error'])
        if 'observation_profile' in selection:
            from scene_profiles import SENSOR_PROFILES
            if selection['observation_profile'] not in SENSOR_PROFILES:raise ValueError('Unsupported scene observation_profile')
        operation=dict(id=uuid.uuid4().hex,target=selection['id'],phase='queued',started=time.time())
        if 'robot_profile_id' in selection:operation['robot_profile_id']=selection['robot_profile_id']
        self.sessions.recover(self,dict(selection,operation=operation))
        return dict(message='Scene load accepted; await operation completion',operation=operation)


class RuntimeSessions:
    def __init__(self,root,port,*,factory=None,identity=None):
        if factory is None:
            from runtime import Runtime
            factory=Runtime
        self.root=Path(root);self.port=port;self.factory=factory
        from identity import runtime_identity
        from metadata_inventory import CatalogueReads
        self.identity=runtime_identity(self.root) if identity is None else identity
        self.stop=threading.Event()
        self.locks={role:threading.Lock() for role in WORKSPACES}
        self.starting={role:threading.Event() for role in WORKSPACES}
        self.reads={role:CatalogueReads() for role in WORKSPACES}
        self.sessions={}

    def workspace_root(self,role):
        return self.root if role=='manipulation' else self.root/'workspaces'/role

    def health(self):
        phases={}
        for role in WORKSPACES:
            owner=self.sessions.get(role)
            snapshot=getattr(owner,'snapshot',{})
            phase='loading' if self.starting[role].is_set() else snapshot.get('phase','loading' if owner else 'not_loaded')
            issue=snapshot.get('startup',{}).get('error')
            if phase=='failed':
                phase='unloaded';issue=snapshot.get('startup',{}).get('error_detail')
            phases[role]={'phase':phase}
            if isinstance(issue,dict):phases[role]['reason_code']=issue.get('code')
        return dict(self.identity,service_phase='stopping' if self.stop.is_set() else 'accepting',workspaces=phases)

    def _start(self,role,selection=None):
        options={'workspace':role,'resource_scan':self.reads[role]}
        if role=='rl':options['legacy_root']=self.root
        if selection is not None:options['initial_selection']=selection
        self.starting[role].set()
        try:
            try:owner=self.factory(self.workspace_root(role),self.port,**options)
            except Exception as error:owner=UnloadedWorkspace(self,role,error,selection)
            self.sessions[role]=owner
            if self.stop.is_set():
                if not isinstance(owner,UnloadedWorkspace):owner.stop.set()
                raise WorkspaceConflict('Runtime is shutting down')
            return owner
        finally:self.starting[role].clear()

    def resolve(self,role):
        if role not in WORKSPACES:raise ValueError('Unknown business workspace')
        with self.locks[role]:
            if self.stop.is_set():raise WorkspaceConflict('Runtime is shutting down')
            owner=self.sessions.get(role)
            if owner is None:return self._start(role)
            state=getattr(owner,'snapshot',{})
            if state.get('phase')=='failed':
                owner.thread.join(timeout=25)
                if owner.thread.is_alive():raise WorkspaceConflict('Workspace cleanup is still in progress')
                if getattr(owner,'cleanup_errors',[]):raise WorkspaceConflict('Workspace cleanup failed: '+' | '.join(owner.cleanup_errors))
                owner=UnloadedWorkspace(self,role,RuntimeError(state['error']),failed_state=state)
                self.sessions[role]=owner
            return owner

    def recover(self,blocked,selection):
        with self.locks[blocked.role]:
            if self.stop.is_set() or self.sessions.get(blocked.role) is not blocked:
                raise WorkspaceConflict('The workspace is stopping or another load was accepted')
            owner=self._start(blocked.role,selection)
            if isinstance(owner,UnloadedWorkspace):raise WorkspaceConflict(owner.snapshot['error'])

    def close(self):
        self.stop.set()
        deadline=time.monotonic()+25
        for owner in list(self.sessions.values()):
            if not isinstance(owner,UnloadedWorkspace):owner.stop.set()
        owners=[];pending=[]
        for role in WORKSPACES:
            if not self.locks[role].acquire(timeout=max(0.,deadline-time.monotonic())):
                pending.append(role);continue
            try:
                owner=self.sessions.get(role)
                if owner is not None and not isinstance(owner,UnloadedWorkspace):
                    owner.stop.set();owners.append(owner)
            finally:self.locks[role].release()
        for owner in owners:owner.thread.join(timeout=max(0.,deadline-time.monotonic()))
        if pending or any(owner.thread.is_alive() for owner in owners):
            raise RuntimeError('Workspace creation or cleanup exceeded the shutdown deadline: '+', '.join(pending or ['runtime worker']))
        errors=[message for owner in owners for message in getattr(owner,'cleanup_errors',())]
        if errors:raise RuntimeError('Workspace cleanup failed: '+' | '.join(errors))


def route_path(path,primary):
    prefix='/api/workspaces/'
    if not path.startswith(prefix):
        if isinstance(primary,RuntimeSessions) and path not in ('/api/health','/api/shutdown'):
            return primary.resolve('manipulation'),path
        return primary,path
    role,separator,suffix=path[len(prefix):].partition('/')
    if not separator or not suffix:raise ValueError('Workspace requests require a workspace and operation')
    sessions=primary if isinstance(primary,RuntimeSessions) else primary.workspace_sessions
    return sessions.resolve(role),'/api/'+suffix


def legacy_rl_report(root,job_id,index):
    import json
    from dataset import identifier
    if type(index) is not int or not 0<=index<=100000:raise ValueError('Invalid report episode')
    folder=Path(root).resolve()/'jobs'/identifier(job_id)
    path=folder/f'rollout-{index:03d}.json'
    if not path.resolve().is_relative_to((Path(root).resolve()/'jobs')):raise ValueError('Report escaped its data root')
    metadata=json.loads((folder/'job.json').read_text(encoding='utf-8'))
    if metadata.get('kind')!='locomotion_test':raise ValueError('Only historical RL test reports can be observed in RL')
    return path
