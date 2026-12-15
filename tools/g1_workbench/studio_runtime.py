"""Persistent Studio business facade over our engine; never starts HTTP serve.

ResourceStore is the static authority. Derived native task bindings live under
runtime/<family>, contain source references, and are recreated from the submitted
immutable versions. Views receive detached recipes/poses, never engine objects.
"""
import copy
from functools import partial
import hashlib
import json
import os
from pathlib import Path
import queue
import stat
import struct
import tempfile
import threading
import time
import traceback

from runtime import Runtime
from dataset import atomic_json,identifier
from studio_skill_gate import skill_is_enabled


def ref_key(reference):return f"{reference['id']}@{reference['version']}"


def resource(resources,collection,reference):
    if not reference:raise ValueError('Select a '+collection+' version')
    value=resources.get(collection,{}).get(ref_key(reference))
    if value is None:raise ValueError('Unknown '+collection+' version '+ref_key(reference))
    if value['meta']['reference']!=reference:raise ValueError('Resource reference mismatch')
    return value


def json_copy(value):return json.loads(json.dumps(value,allow_nan=False))


def document_sha(value):return hashlib.sha256(json.dumps(value,sort_keys=True,separators=(',',':'),ensure_ascii=False,allow_nan=False).encode()).hexdigest()


def native_model_package(runtime,model,module):
    """Reuse only a fully verified install of the current deployment contract.

    Re-export into disposable storage to use the package adapter's exact
    inference metadata rules, rather than duplicating them here. ZIP timestamps
    are not identity; the complete manifest contains every payload hash/size.
    Existing packages, installs and user configuration are never replaced.
    """
    from task_packages import ModuleRegistry,export_task_package
    registry=runtime.modules.registry
    existing=next((entry for entry in registry.list() if entry['id'].casefold()==module.casefold()),None)
    if existing and (existing['id']!=module or existing.get('error')):
        raise ValueError('Existing Studio model module is invalid: '+str(existing.get('error') or 'Module ID case collision'))
    output=runtime.root/'model-packages'/module;package=output/'task-package.zip'
    description=model['meta'].get('description')
    if description is None or isinstance(description,str) and not description.strip():description=model['meta']['name']
    config=dict(checkpoint=model['path'],id=module,title=model['meta']['name'],description=description,task_id=module)
    if existing is None and not package.exists():
        return Path(export_task_package(dict(config,output=str(output)))['package']),False
    output.parent.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='.studio-model-check-',dir=output.parent) as temporary:
        scratch=Path(temporary)
        expected=export_task_package(dict(config,output=str(scratch/'current')))['manifest']
        if package.exists():
            # Reuse the archive validator (paths, limits, hashes and contracts),
            # without importing into or mutating the resident registry.
            cached=ModuleRegistry(scratch/'cache').import_package(package)
            if cached['manifest']!=expected:raise ValueError('Studio model package differs from the current model; replacement requires a new model version')
        if existing is not None:
            # resolve() requires enabled; verify before changing that permission.
            verified=registry._entry(module,verify=True)
            if verified['manifest']!=expected:raise ValueError('Studio model module ID already exists with different content or contract')
            with registry._lock:
                if registry._entry(module)!=verified:raise ValueError('Studio model module changed during verification; retry')
            return package,True
    return package,False


def published_model_metadata(path, provenance, step):
    """Match Core's ACT import metadata using the actual checkpoint, not reports.

    Recognition is not a load/quality assessment. Native RL provenance remains
    unchanged; this function never opens weights or allocates a model.
    """
    from studio_models import SCHEMA,LEGACY_SCHEMA,POLICY_SCHEMA
    if provenance is not None and not isinstance(provenance,dict):
        raise ValueError('Published model provenance must be a JSON object')
    result=copy.deepcopy(provenance or {})
    declared_act=result.get('provider') in ('act','lerobot-act')
    if not path.is_dir():
        if declared_act:raise ValueError('ACT publication requires a checkpoint directory with contract/config')
        return result,step
    def read_metadata(name):
        try:stream=(path/name).open('rb')
        except FileNotFoundError:return None
        with stream:
            if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
                raise ValueError('Model metadata must be a regular JSON file: '+name)
            data=stream.read(1024*1024+1)
        if len(data)>1024*1024:raise ValueError('Model metadata exceeds 1 MiB: '+name)
        value=json.loads(data.decode('utf-8'))
        if not isinstance(value,dict):raise ValueError('Model metadata must be a JSON object: '+name)
        return value
    policy_manifest=read_metadata('policy-contract.json')
    manifest=read_metadata('act-contract.json')
    config=read_metadata('config.json')
    if manifest is None and policy_manifest is not None and config is not None:
        if policy_manifest.get('schema')!=POLICY_SCHEMA:
            raise ValueError('Unsupported multi-policy manifest schema')
        provider=str(policy_manifest.get('provider') or config.get('type') or 'policy').lower()
        recipe=policy_manifest.get('training_recipe') or {}
        chunk=int(recipe.get('chunk_size') or config.get('horizon') or config.get('action_chunk_size') or 1)
        horizon=int(recipe.get('n_action_steps') or config.get('n_action_steps') or chunk)
        if 'training_step' in policy_manifest and isinstance(policy_manifest['training_step'], int):
            step=policy_manifest['training_step']
        execution=result.get('execution',{})
        if not isinstance(execution,dict):execution={}
        result['training_summary']=copy.deepcopy(provenance or {})
        result.update(provider=provider,diagnostic_only=bool(policy_manifest.get('diagnostic_only',False)),
            sampling_scope=copy.deepcopy(policy_manifest.get('sampling_scope',dict(kind='full-release',episode_ids=[]))),
            execution=dict(execution,chunk_size=chunk,source_n_action_steps=horizon))
        return result,step
    configured_act=config is not None and config.get('type')=='act'
    if manifest is None and not configured_act and not declared_act:return result,step
    if manifest is None or config is None:raise ValueError('ACT publication requires act-contract.json and config.json')
    if not configured_act or manifest.get('schema') not in (SCHEMA,LEGACY_SCHEMA):
        raise ValueError('Unsupported ACT manifest schema or config.type')
    diagnostic=manifest.get('diagnostic_only',False)
    if type(diagnostic) is not bool:raise ValueError('ACT diagnostic_only must be boolean')
    scope=copy.deepcopy(manifest.get('sampling_scope',dict(kind='unknown',episode_ids=[]) if not diagnostic else None))
    if not isinstance(scope,dict):raise ValueError('Diagnostic ACT metadata requires a structured sampling_scope')
    kind=scope.get('kind');episodes=scope.get('episode_ids')
    if not isinstance(kind,str) or not kind.strip():raise ValueError('ACT sampling_scope.kind must be nonempty text')
    if (not isinstance(episodes,list) or any(not isinstance(e,str) or not e.strip() for e in episodes)
            or len(set(episodes))!=len(episodes)):
        raise ValueError('ACT sampling_scope episode IDs must be nonempty unique strings')
    if (kind=='single-training-episode-overfit' or len(episodes)==1) and not diagnostic:
        raise ValueError('Single-episode ACT sampling scope must retain diagnostic_only=true')
    if (diagnostic and not episodes) or (kind=='single-training-episode-overfit' and len(episodes)!=1):
        raise ValueError('Diagnostic ACT sampling scope must retain actual source episode IDs')
    chunk=config.get('chunk_size');horizon=config.get('n_action_steps')
    if type(chunk) is not int or not 0<chunk<2**64:
        raise ValueError('ACT config.chunk_size must be a positive integer')
    if type(horizon) is not int or not 0<horizon<=chunk:
        raise ValueError('ACT config.n_action_steps must fit chunk_size')
    if 'training_step' in manifest:
        actual_step=manifest['training_step']
        if type(actual_step) is not int or not 0<=actual_step<2**64:
            raise ValueError('ACT training_step must be a nonnegative integer')
        if step is not None and (type(step) is not int or step!=actual_step):
            raise ValueError('ACT checkpoint training_step differs from its training report')
        step=actual_step
    execution=result.get('execution',{})
    if not isinstance(execution,dict):raise ValueError('Published provenance.execution must be a JSON object')
    result['training_summary']=copy.deepcopy(provenance or {})
    result.update(provider='act',diagnostic_only=diagnostic,sampling_scope=scope,
        execution=dict(execution,chunk_size=chunk,source_n_action_steps=horizon))
    return result,step


def replace_display_file(pending,path,stop):
    """Disposable view output only: short, bounded Windows handle-sharing grace."""
    deadline=time.monotonic()+.1
    for attempt in range(5):
        try:return os.replace(pending,path)
        except OSError as error:
            remaining=deadline-time.monotonic()
            if os.name!='nt' or getattr(error,'winerror',None) not in (5,32,33) or attempt==4 or remaining<=0:
                raise
            if stop.wait(min(.01*(attempt+1),remaining)):raise


class ResidentStopUnconfirmed(RuntimeError):
    """The requested control stop failed; terminal evidence must retain ownership."""


class StudioRuntime(Runtime):
    """One physics owner, with additional commands admitted on that same thread."""
    def __init__(self,*args,**kwargs):
        self.studio_robot_profile=kwargs.pop('studio_robot_profile',None)
        self.studio_initial_environment=kwargs.pop('initial_environment_document',None)
        self.studio_evaluator=None
        self.studio_outcome=None
        self.studio_home=None
        self.studio_capture_admission=None
        super().__init__(*args,**kwargs)

    def create_scene_registry(self,selection):
        scenes=super().create_scene_registry(selection)
        if self.studio_initial_environment is not None:scenes.initial=copy.deepcopy(self.studio_initial_environment)
        return scenes

    def create_scene(self,document,**options):
        self._restore_home()
        if self.workspace=='rl':
            from studio_rl_preview import StudioRLPreview
            return StudioRLPreview(document,self.studio_robot_profile or 'zealot-g1-stand23')
        return super().create_scene(document,**options)

    def _restore_home(self):
        home=getattr(self,'studio_home',None)
        if home is None:return
        try:
            physics=home['physics']
            if not getattr(physics,'_closed',False):physics.set_home_gravity_compensation(home['previous_gravity_compensation'])
        finally:self.studio_home=None

    def run(self):
        try:return super().run()
        finally:self._restore_home()

    def request(self,operation,payload):
        if not operation.startswith('studio/'):return super().request(operation,payload)
        # Private typed facade commands still run on the original owner queue;
        # they do not pass through the legacy GUI workspace route vocabulary.
        from concurrent.futures import Future,TimeoutError
        if self.stop.is_set():raise ValueError('Runtime is shutting down')
        future=Future();future.abandoned=threading.Event()
        with self.lock:self.queue.put_nowait((operation,payload,future))
        try:return future.result(timeout=30)
        except TimeoutError:
            future.abandoned.set();future.cancel();raise ValueError('Studio engine command timed out; inspect resident session before retrying')

    def _require_capture_scope(self,task,environment,*,workflow=None,automatic=False):
        admission=getattr(self,'studio_capture_admission',None)
        if admission is None:return super()._require_capture_scope(task,environment,workflow=workflow,automatic=automatic)
        from task_workflows import resolve_workflow
        plan=admission['plan'];route=admission['commands'][0][0]
        if task['id']!=plan['task_id'] or document_sha(task)!=plan['source_task_sha256']:
            raise ValueError('Capture source task changed after admission')
        if automatic!=(route=='agent/start'):raise ValueError('Capture admission stage mismatch')
        frozen=resolve_workflow(task);selected=plan['workflow']
        allowed=copy.deepcopy(frozen)
        allowed['collection']['method']=plan['method']
        allowed['collection']['target_episodes']=selected['collection']['target_episodes']
        if selected!=allowed or (workflow is not None and workflow!=selected):
            raise ValueError('Capture execution may change only method and target; frozen goal/variation/posture/seed must match')
        # Qualification still checks the selected body/environment/teacher and
        # every frozen physical field. Store and episode task snapshots retain
        # the original bytes; only this detached execution view has job quotas.
        execution_task=copy.deepcopy(task);execution_task['workflow']=copy.deepcopy(selected)
        return super()._require_capture_scope(execution_task,environment,workflow=selected,automatic=automatic)

    def _command(self,operation,payload):
        if operation in ('pause','run') and getattr(self,'studio_home',None):
            raise ValueError('Robot Home does not support Pause/Resume; cancel Home before another controller runs')
        if operation in ('home','shutdown','policy/stop','studio/stop') and getattr(self,'studio_home',None):
            self.native_result.update(phase='cancelled',message=payload.get('reason','Robot Home stopped'))
            self._restore_home();self.running=False
        if operation=='studio/capture/status':
            return dict(collection=self.collection,collection_stopping=self.collection_stopping,
                episode=json_copy(self.store.active),agent=json_copy(self.agent),sampling=self.sampling.status(),error=self.error)
        if operation=='studio/capture/plan':
            if self.collection or self.store.active or self.agent or self.collection_stopping:
                raise ValueError('Finish the current capture transaction before preparing another')
            from studio_capture import prepare_capture_plan
            plan=payload['plan'];task=self.store.task(plan['source_task_id'])
            lease=self.lease
            controller=lease['source'] if lease and lease['until']>time.monotonic() else None
            if plan['method']=='manual' and controller!='manual':
                raise ValueError('Manual capture requires a connected manual controller; selecting this mode does not start teleoperation')
            prepared=prepare_capture_plan(task,dict(method=plan['method'],episodes=plan['episodes'],stop_on_failure=plan['stop_on_failure']),
                capture_id=plan['capture_id'],existing_episodes=self.store.episodes(task['id']),
                external_controller=controller if controller!='manual' else None)
            if plan!=prepared['plan']:raise ValueError('Capture plan differs from the frozen task/current episode baseline')
            self.studio_capture_admission=dict(plan=json_copy(plan),commands=copy.deepcopy(prepared['start_commands']))
            return dict(plan=json_copy(plan),message='Job-local capture plan validated; original task retained')
        if operation=='studio/capture/abort':
            self.studio_capture_admission=None
            return dict(message='Unused capture admission cleared')
        admission=getattr(self,'studio_capture_admission',None)
        if admission is not None and operation in ('collection/start','agent/start'):
            route,expected=admission['commands'][0]
            if operation!=route or payload!=expected:
                self.studio_capture_admission=None
                raise ValueError('Capture start command differs from its single-use admitted plan')
            try:result=super()._command(operation,payload)
            except Exception:
                self.studio_capture_admission=None
                raise
            admission['commands'].pop(0)
            if not admission['commands']:self.studio_capture_admission=None
            return result
        if operation=='studio/stop':
            if self.store.active:raise ValueError('Finish or discard capture before stopping a skill')
            if self.modules.active:self.modules.pause()
            if self.policy:self.policy.suspend()
            if self.native_motion:
                self.native_motion.cancel();self.native_motion=None
                if self.native_result:self.native_result.update(phase='cancelled',message=payload.get('reason','Execution cancelled'))
            self.studio_home=None;self.studio_evaluator=None;self.running=False;self.lease=None
            self.sim.hold()
            return dict(stopped=True,sim_time=float(self.sim.time),message='Owner acknowledged stopped control; resources retained')
        if operation=='studio/scene/load':
            allowed,reason=self.scenes.allowed()
            if not allowed:raise ValueError(reason)
            self.scenes.pending=payload['environment']
            self.scenes.pending_profile=payload.get('observation_profile_id') if self.workspace=='manipulation' else None
            self.scenes.pending_robot=payload['robot_profile_id']
            self.scenes.operation=dict(id=payload['request_id'],kind='load',phase='loading',started=time.time())
            return dict(message='Studio scene transaction accepted; awaiting preparation')
        if operation=='studio/act/load':
            if self.running or self.collection or self.store.active or self.modules.active or self.native_motion:
                raise ValueError('Release the current robot controller before loading ACT')
            if self.policy:raise ValueError('Unload the resident policy first')
            from studio_models import validate,act_worker,clocked_session_type
            task=payload['task']
            manifest,_,_=validate(payload['checkpoint'],self.sim.digest,task,payload['parameters'])
            from robot_contracts import require_robot_match
            from physics_contract import require_physics_contract
            from scene_profiles import normalize_observation_contract
            from environment_catalog import normalize_environment_contract
            actual=self.sim.state()
            require_robot_match(actual,manifest)
            require_physics_contract(actual['physics_contract'],manifest['physics_contract'])
            if normalize_observation_contract(actual['observation_profile'])!=normalize_observation_contract(manifest['observation_profile']):
                raise ValueError('Selected scene sensors differ from ACT frozen observation contract')
            if normalize_environment_contract(actual['environment_contract'])!=normalize_environment_contract(manifest['environment_contract']):
                raise ValueError('Selected scene geometry differs from ACT frozen environment contract')
            self.task_id=task['id'];self.error=None
            self.policy=clocked_session_type()(payload['checkpoint'],self.sim.digest,payload.get('device','cpu'),
                expected_task=task,_worker_target=partial(act_worker,parameters=payload['parameters']))
            self.policy_instruction=task['instruction']
            return dict(message='ACT loading in its isolated model worker')
        if operation=='studio/smolvla/load':
            if self.running or self.collection or self.store.active or self.modules.active or self.native_motion or self.policy:
                raise ValueError('Release the current controller/model before loading SmolVLA')
            from policy_session import validate_contract
            from studio_models import clocked_session_type
            from robot_contracts import require_robot_match
            source=payload['source_task'];actual=self.sim.state()
            require_robot_match(actual,source)
            validate_contract(payload['checkpoint'],self.sim.digest,source)
            self.policy=clocked_session_type()(payload['checkpoint'],self.sim.digest,payload.get('device','cpu'),expected_task=source,n_action_steps=payload.get('n_action_steps'))
            self.task_id=payload['task']['id'];self.policy_instruction=source['instruction'];self.error=None
            return dict(message='SmolVLA loading in the original isolated policy worker; world retained')
        if operation=='studio/task/bind':
            if self.store.active:raise ValueError('Finish the active episode before selecting another task')
            task=payload['task'];path=self.store.root/'tasks'/(task['id']+'.json')
            if path.exists() and json.loads(path.read_text(encoding='utf-8'))!=task:
                raise ValueError('Derived task binding changed without a new static version')
            if not path.exists():atomic_json(path,task)
            self.task_id=task['id']
            if self.inventory:self.inventory.request_refresh()
            return dict(task=task,message='Frozen Studio task version bound to resident engine')
        if operation=='studio/task/prepare_fixed_example':
            from studio_fixed_example import prepare_fixed_example
            return prepare_fixed_example(self,payload['task'],payload['manifest'],payload['parameters'])
        if operation=='studio/task/prepare_initial_state':
            from studio_fixed_example import prepare_task_initial_state
            return prepare_task_initial_state(self,payload['task'],payload['parameters'])
        if operation=='studio/policy/run':
            if not self.policy or self.policy.status!='ready':raise ValueError('Wait for the resident policy to be ready')
            if self.running or self.collection or self.store.active:raise ValueError('Another controller already owns this robot')
            from grasp_task import setup_episode,observation_context,posture_profile,GraspEvaluator
            task=payload['task']
            reset=payload.get('reset_before_test',False)
            if reset and payload.get('assembly_skill'):
                raise ValueError('Assembly skill invocation cannot implicitly reset the scene')
            if not reset and self.policy.execution.get('diagnostic_only'):
                # This checkpoint has evidence only at its original fixed
                # initial condition. Check measured state; never move it here.
                import numpy as np
                condition=task['workflow']['success']
                expected=np.asarray(task['workflow']['collection']['variation']['object_positions_m'][0])
                actual=np.asarray(self.sim.physics.world_from_objects[condition['object_id']])[:3,3]
                ready=posture_profile(task)['ready_arm']
                measured=dict(zip(self.sim.names,self.sim.physics.positions))
                if np.linalg.norm(actual-expected)>.001 or any(abs(measured[name]-value)>.02 for name,value in ready.items()):
                    raise ValueError('Single-episode model requires its verified initial pose. Use an explicit Training reset-before-test; Assembly retains the current world')
            self.policy.suspend()
            context=(setup_episode(self.sim,task,seed=payload.get('seed',42),index=payload.get('index',0))
                     if reset else observation_context(self.sim,task))
            self.studio_evaluator=GraspEvaluator(task,context)
            self.studio_outcome=None
            self.studio_context=context
            self.running=True
            return dict(message='Resident policy started; awaiting observed completion',context=context)
        if operation=='studio/home':
            if (self.running or self.collection or self.store.active or self.modules.active or self.native_motion
                    or self.studio_evaluator is not None):
                raise ValueError('Stop the active controller and capture before robot Home')
            if self.policy:self.policy.suspend()
            from nexus_model import home_position
            targets=({coordinate['name']:coordinate['home'] for coordinate in self.sim.robot_model.controller}
                     if self.sim.robot_model else {name:home_position(name) for name in self.sim.names})
            physics=self.sim.physics
            previous=physics.set_home_gravity_compensation(True)
            self.studio_home=dict(started=float(self.sim.time),targets=targets,stable_seconds=0.,stable_since=None,
                physics=physics,previous_gravity_compensation=previous)
            try:self.sim.command(targets)
            except BaseException:
                self._restore_home()
                raise
            self.native_result=dict(phase='running',message='Robot Home is moving joints; scene objects and clock retained')
            self.running=True
            return dict(message=self.native_result['message'])
        if operation=='studio/snapshot':
            self.publish()
            return dict(snapshot=json_copy(self.snapshot),outcome=json_copy(self.studio_outcome))
        return super()._command(operation,payload)

    def can_advance_simulation(self,dt=.02):
        # Control time waits for inference; stale asynchronous commands must not
        # consume the task budget while the child is still producing an action.
        if self.running and self._policy_controls_simulation() and self.policy and (self.policy.status!='ready' or self.policy.pending):return False
        return super().can_advance_simulation(dt)

    def _policy_controls_simulation(self):
        return self.policy is not None and not getattr(self,'studio_home',None) and getattr(self,'native_motion',None) is None

    def native_step(self):
        super().native_step()
        if self.studio_home:
            home=self.studio_home;measured=dict(zip(self.sim.names,self.sim.physics.positions))
            errors={'rad':[],'m':[]}
            try:
                for name,target in home['targets'].items():
                    kind=self.sim.physics.joint_types[name]
                    if kind not in ('revolute','continuous','prismatic'):raise ValueError('Unsupported Home coordinate type: '+kind)
                    errors['m' if kind=='prismatic' else 'rad'].append(abs(measured[name]-target))
            except BaseException:
                self._restore_home();self.running=False
                raise
            angular=max(errors['rad'],default=0.);linear=max(errors['m'],default=0.)
            now=float(self.sim.time)
            if angular<.02 and linear<.02:
                if home['stable_since'] is None:home['stable_since']=now
                home['stable_seconds']=now-home['stable_since']
            else:home['stable_since']=None;home['stable_seconds']=0.
            elapsed=float(self.sim.time)-home['started']
            if home['stable_seconds']>=.3 or elapsed>=30.:
                self.native_result=dict(phase='completed' if home['stable_seconds']>=.3 else 'failed',
                    message='Robot Home reached' if home['stable_seconds']>=.3 else 'Robot Home convergence timed out',
                    maximum_angular_error_rad=angular,maximum_prismatic_error_m=linear,
                    angular_tolerance_rad=.02,prismatic_tolerance_m=.02,stable_seconds=home['stable_seconds'],
                    scene_reset=False,sim_time=float(self.sim.time))
                self._restore_home();self.running=False;self.sim.hold()
        if self.studio_evaluator is not None:
            result=self.studio_evaluator.update(self.sim,valid_action=not bool(self.error))
            if result['done']:
                self.studio_outcome=json_copy(result)
                self.studio_evaluator=None;self.running=False
                if self.policy:self.policy.suspend()
                self.sim.hold()


class Owner:
    """Long-lived protocol owner; stdin and frame polling remain responsive."""
    def __init__(self,data_root,emit):
        self.root=Path(data_root).resolve()
        self.emit_raw=emit
        self.runtime=None;self.role=None;self.scene_ref=None;self.model_ref=None
        self.context=None;self.model=None;self.task=None
        self.loaded_skills={}
        self.execution_budget=None
        self.cancel_receipt=None
        self.work=queue.Queue();self.stop=threading.Event();self.cancel=threading.Event()
        self.active=None;self.context_lock=threading.Lock()
        self.executor=threading.Thread(target=self._execute_loop,name='studio-business',daemon=True)
        self.frames=threading.Thread(target=self._frame_loop,name='studio-publication',daemon=True)
        self.executor.start();self.frames.start()

    def emit(self,context,event,**fields):
        self.emit_raw(dict(protocol_version=1,request_id=context['request_id'],job_id=context['job_id'],
                           generation=context['generation'],event=event,**fields))

    def submit(self,context):
        if self.stop.is_set():raise ValueError('Studio worker stopped; restart it before submitting another operation')
        if context.get('protocol_version')!=1 or context.get('runtime_version')!='studio-robotics-v1':
            raise ValueError('Unsupported robotics protocol/runtime version')
        if Path(context['data_root']).resolve()!=self.root:raise ValueError('Worker data root cannot change during a session')
        self.work.put(json_copy(context))

    def snapshot(self):
        runtime=self.runtime
        if runtime is None:return {}
        with runtime.lock:
            wire=runtime.snapshot_wire
            return json.loads(wire) if wire else json_copy(runtime.snapshot)

    def check(self):
        if self.stop.is_set() or self.cancel.is_set():
            receipt=getattr(self,'cancel_receipt',None);active=getattr(self,'active',None)
            evidence=receipt['evidence'] if receipt and active and (receipt['job_id'],receipt['generation'])==(active['job_id'],active['generation']) else None
            error=ResidentStopUnconfirmed('Resident model cancellation stop remains unconfirmed') if evidence and evidence.get('stop_confirmed') is False else InterruptedError('Operation cancelled')
            if evidence is not None:error.evidence=json_copy(evidence)
            raise error
        if self.runtime and self.runtime.stop.is_set():raise RuntimeError(self.runtime.error or 'Resident engine stopped')
        budget=self.execution_budget
        if budget and self.runtime:
            elapsed=float(self.runtime.sim.time)-budget['started_sim']
            wall_expired=budget.get('deadline_monotonic') is not None and time.monotonic()>=budget['deadline_monotonic']
            if elapsed>=budget['timeout_sim_s'] or wall_expired:
                self.execution_budget=None
                reason='Agent wall-clock budget exhausted' if wall_expired else 'Orchestration simulation budget exhausted'
                result=self.runtime.request('studio/stop',dict(reason=reason))
                if result.get('stopped') is not True:raise RuntimeError('Execution timeout stop remains unconfirmed')
                raise TimeoutError('Orchestration simulation budget exhausted; owner confirmed stopped control')

    def wait(self,condition,*,timeout=300,message='Waiting for engine'):
        deadline=time.monotonic()+timeout;last=0
        while True:
            self.check()
            value=condition()
            if value is not None and value is not False:return value
            if time.monotonic()>deadline:raise TimeoutError(message)
            if self.active and time.monotonic()-last>1:
                last=time.monotonic();self.emit(self.active,'progress',progress=None,message=message)
            self.stop.wait(.025)

    def _stop_failed_policy(self,context,runtime,detail):
        """A prediction error terminates the job only after control is stopped."""
        stop_error=None
        if not runtime.stop.is_set():
            try:
                receipt=runtime.request('studio/stop',dict(reason=detail))
                if receipt.get('stopped') is True:return
                stop_error='Resident engine did not confirm stopped control'
            except Exception as error:stop_error=str(error)
        previous=self.model_ref
        try:self._close_runtime()
        except Exception as error:
            # A failed shutdown cannot admit another controller into this
            # persistent worker. Restart must reap its owned process tree.
            self.stop.set()
            raise RuntimeError(detail+'; control stop unconfirmed; restart the Studio worker: '+str(error)) from error
        self.emit(context,'unloaded',scene=True,model=previous)
        if stop_error:print('Policy failure required resident shutdown: '+stop_error,flush=True)

    def _wait_policy_outcome(self,context,runtime):
        def done():
            state=self.snapshot();policy=state.get('policy') or {}
            if policy.get('status')=='failed' or policy.get('error'):
                raise RuntimeError(policy.get('error') or 'Resident policy prediction failed')
            if state.get('error'):raise RuntimeError(state['error'])
            if runtime.stop.is_set():raise RuntimeError(runtime.error or 'Resident engine stopped during policy execution')
            return runtime.studio_outcome
        try:return self.wait(done,timeout=1800,message='Executing resident model; waiting for measured task completion')
        except RuntimeError as error:
            if isinstance(error,ResidentStopUnconfirmed):raise
            policy=self.snapshot().get('policy') or {};detail=policy.get('error') or str(error)
            self._stop_failed_policy(context,runtime,detail)
            raise RuntimeError(detail) from error

    def _record_policy_trial(self,context,trial):
        directory=self.root/'evaluations'/identifier(context['job_id'])
        for candidate in (directory.parent,directory):
            if candidate.is_symlink() or candidate.is_junction():raise ValueError('Linked evaluation output is unsupported')
        directory.mkdir(parents=True,exist_ok=True)
        path=directory/f"episode-{trial['index']:04d}.json"
        if path.exists():raise ValueError('Evaluation trial records are immutable; start a new job')
        atomic_json(path,trial)
        return str(path)

    def _drain_capture(self,runtime):
        runtime.request('collection/stop',{})
        deadline=time.monotonic()+10
        while time.monotonic()<deadline:
            state=self.snapshot();state.update(runtime.request('studio/capture/status',{}))
            if (not state.get('collection') and not state.get('collection_stopping')
                    and state.get('episode') is None and (state.get('sampling') or {}).get('phase')=='idle'):
                return state
            if runtime.stop.is_set():raise RuntimeError('Resident engine stopped before capture finalization was confirmed')
            time.sleep(.025)
        raise TimeoutError('Capture stop did not publish a durable idle writer')

    def _execute_loop(self):
        while not self.stop.is_set():
            try:context=self.work.get(timeout=.1)
            except queue.Empty:continue
            self.active=context;self.cancel_receipt=None;self.cancel.clear()
            with self.context_lock:self.context=context
            self.emit(context,'started',message='Studio simulation worker accepted operation')
            try:
                success,evidence,message=self.execute(context)
                self.emit(context,'completed',success=success,evidence=evidence,message=message)
            except InterruptedError as error:self.emit(context,'cancelled',message=str(error),evidence=getattr(error,'evidence',{}))
            except Exception as error:
                traceback.print_exc();self.emit(context,'failed',message=str(error),evidence=getattr(error,'evidence',{}))
            finally:self.active=None

    def _role(self,contract):return 'rl' if contract['base_mode']=='floating' else 'manipulation'

    def _close_runtime(self):
        runtime=self.runtime
        if runtime:
            runtime.stop.set();runtime.thread.join(timeout=20)
            if runtime.thread.is_alive():raise RuntimeError('Resident engine did not acknowledge shutdown')
        self.runtime=None;self.role=None;self.scene_ref=None;self.model_ref=None;self.model=None;self.task=None
        self.loaded_skills.clear()

    def load_scene(self,context,scene):
        from studio_scene import materialize_scene
        materialized=materialize_scene(scene)
        role=self._role(scene['contract']);layout=scene.get('layout') or {}
        environment=layout.get('environment_id',layout.get('id','flat' if role=='rl' else 'g1-nearbench-blocks'))
        options=dict(id=environment)
        if role=='manipulation':
            options['robot_profile_id']=scene['contract']['robot_profile']
            profile=layout.get('observation_profile_id')
            if profile:options['observation_profile']=profile
        if self.runtime is not None and self.role!=role:
            if self.model_ref:raise ValueError('Unload the current model before switching fixed/floating robot profiles')
            self._close_runtime()
        if self.runtime is None:
            options['operation']=dict(id=context['request_id'],kind='load',phase='loading',started=time.time())
            self.role=role
            self.runtime=StudioRuntime(self.root/'runtime'/role,workspace=role,initial_selection=options,
                studio_robot_profile=scene['contract']['robot_profile'],initial_environment_document=materialized['environment'])
            self.wait(lambda:self.runtime.ready.is_set(),message='Preparing the selected scene')
            if self.runtime.error:raise RuntimeError(self.runtime.error)
        else:
            result=self.runtime.request('studio/scene/load',dict(materialized,request_id=context['request_id']))
            def ready():
                state=self.snapshot();operation=state.get('scene_operation') or {}
                if operation.get('phase')=='failed':raise RuntimeError(operation.get('error','Scene preparation failed'))
                return not self.runtime.scenes.busy
            self.wait(ready,message='Preparing scene transaction')
        self.scene_ref=scene['meta']['reference']
        self.scene_materialization=materialized
        self.runtime._display_interest=time.perf_counter()
        self.emit(context,'scene_loaded',scene=self.scene_ref)

    def bind_task(self,context,task,*,model_manifest=None):
        if self.runtime is None:raise ValueError('Load the task scene first')
        from studio_task_contract import selected_workflow,require_same_physical_task
        from robot_contracts import simulation_contract
        from scene_profiles import observation_contract
        config=task.get('configuration') or {}
        workflow=selected_workflow(task)
        reference=task['meta']['reference']
        binding=ref_key(reference)
        model_reference=None;manifest_sha=None
        if model_manifest is not None:
            model_reference=context.get('request',{}).get('model') or self.model_ref
            manifest_sha=hashlib.sha256(json.dumps(model_manifest,sort_keys=True,separators=(',',':'),ensure_ascii=False,allow_nan=False).encode()).hexdigest()
            binding=json.dumps(dict(task=reference,model=model_reference,manifest_sha256=manifest_sha),sort_keys=True,separators=(',',':'))
        identifier='studio-'+hashlib.sha256(binding.encode()).hexdigest()[:32]
        if model_manifest is not None:
            expected=dict(workflow=workflow,instruction=config.get('instruction',model_manifest['task'].get('instruction','')))
            require_same_physical_task(model_manifest['task'],expected)
            native=copy.deepcopy(model_manifest['task'])
            # The source checkpoint's task and provenance remain untouched.
            # This is an explicit, versioned Studio runtime task derivation.
            native['id']=identifier
            native['title']=task['meta']['name']
            native['instruction']=expected['instruction']
            native['workflow']=workflow
        else:
            native=dict(id=identifier,title=task['meta']['name'],instruction=config.get('instruction',task['meta']['description']),
                workflow=workflow,robot_contract=simulation_contract(self.runtime.sim),
                environment_contract=self.runtime.sim.environment_contract,
                observation_profile=observation_contract(self.runtime.sim.scene_description.observation_profile),
                physics_contract=self.runtime.sim.state()['physics_contract'])
        native['studio_source_ref']=reference
        native['studio_source_kind']='immutable-resource-store-task'
        if model_manifest is not None:
            native['studio_model_source_task']=copy.deepcopy(model_manifest['task'])
            native['studio_binding_model_ref']=model_reference
            native['studio_model_manifest_sha256']=manifest_sha
        self.runtime.request('studio/task/bind',dict(task=native))
        self.task=native
        return native

    def _ensure_scene(self,context,request):
        resources=context['resources'];reference=request.get('scene')
        if not reference and request.get('task'):reference=resource(resources,'tasks',request['task'])['scene']
        if reference and self.scene_ref!=reference:
            raise ValueError('Explicitly load the selected scene version before loading a model or executing')
        if self.runtime is None:raise ValueError('Select and explicitly load a scene')

    def _native_job(self,context,kind,config,*,accepted=None):
        runtime=self.runtime
        result=accepted or runtime.request('job/start',dict(kind=kind,config=config))
        job=result.get('job',result);job_id=job['id']
        self.emit(context,'progress',progress=None,message='Native worker job '+job_id)
        def done():
            path=runtime.root/'jobs'/job_id/'job.json'
            record=json.loads(path.read_text(encoding='utf-8'))
            progress=path.with_name('progress.json')
            if record['status'] in ('failed','interrupted'):raise RuntimeError(record.get('error','Native worker failed'))
            if record['status']=='cancelled':raise InterruptedError('Native worker acknowledged cancellation')
            return record if record['status']=='completed' else None
        try:record=self.wait(done,timeout=86400,message='Native worker '+job_id+' is running')
        except InterruptedError as cancellation:
            if runtime.jobs.process:runtime.request('job/cancel',{})
            # Cancel ACK is not terminal; retain ownership until worker exits.
            deadline=time.monotonic()+20
            while runtime.jobs.process and time.monotonic()<deadline:time.sleep(.025)
            if runtime.jobs.process:raise RuntimeError('Native worker cancellation still pending; controller remains owned')
            checkpoint=runtime.root/'jobs'/job_id/'checkpoint.json'
            receipt=json.loads(checkpoint.read_text(encoding='utf-8')) if checkpoint.is_file() else {}
            path=Path(receipt['directory'])/receipt['artifact'] if receipt.get('directory') and receipt.get('artifact') else None
            cancellation.evidence=dict(native_job_id=job_id,checkpoint_saved=bool(path and path.is_file()),checkpoint=str(path) if path else None,training_step=receipt.get('training_step'))
            raise cancellation
        directory=runtime.root/'jobs'/job_id
        reports={}
        for name in ('evaluation','validation','export','training-summary','checkpoint','dataset-release'):
            path=directory/(name+'.json')
            if path.is_file():reports[name]=json.loads(path.read_text(encoding='utf-8'))
        return dict(native_job=record,reports=reports,log_path=str(directory/'worker.log'))

    def publish_model(self,context,checkpoint,contract,*,step=None,provenance=None):
        path=Path(checkpoint).resolve(strict=True)
        provenance,step=published_model_metadata(path,provenance,step)
        reference=dict(id='model-'+context['job_id']+'-'+hashlib.sha256(str(path).encode()).hexdigest()[:8],version=1)
        model=dict(meta=dict(reference=reference,name='Trained model '+context['job_id'],description='Simulation checkpoint; evaluation is a separate operation'),
            contract=contract,path=str(path),source_job=context['job_id'],training_step=step,provenance=provenance or {})
        self.emit(context,'model',model=model)
        return reference

    def execute(self,context):
        request=context['request'];parameters=request.get('parameters') or {};resources=context['resources']
        if parameters.get('real_hardware'):raise ValueError('Only simulation operations are supported')
        operation=request['operation']
        if parameters.get('runtime_operation'):
            self._ensure_scene(context,request)
            route=parameters['runtime_operation']
            if route in ('workflow/task/save','workflow/task/duplicate','workflow/task/archive'):
                raise ValueError('Static task versions are owned by Studio ResourceStore; save a new task version through the TaskEditor')
            allowed={'workflow/data/preview','workflow/episode/review','workflow/episode/review_batch',
                'workflow/dataset/export','workflow/model/export','workflow/model/import',
                'module/import','module/configure','module/enable','module/remove','module/quarantine',
                'operator/register','operator/remove','operator/observe','view'}
            if route not in allowed:raise ValueError('Use a typed operation for scene/model/control ownership; unsupported generic route '+route)
            result=self.runtime.request(route,parameters.get('payload',{}))
            if isinstance(result,dict) and result.get('job'):
                evidence=self._native_job(context,None,{},accepted=result)
                return None,evidence,'Native export worker completed; artifact receipt retained'
            if self.runtime.modules.future:
                self.wait(lambda:not self.runtime.modules.future,message='Waiting for native module import/configuration')
                operation_state=self.snapshot().get('module_operation') or {}
                if operation_state.get('phase')=='failed':raise RuntimeError(operation_state.get('error','Module operation failed'))
                result=dict(result,operation=operation_state)
            return None,result,'Native resource operation completed; task success remains unassessed'
        if operation in ('validate_agent','validate_orchestration','test_agent','run_orchestration'):
            from studio_agent import execute_agent_operation
            return execute_agent_operation(self,context)
        if operation in ('load_skill','unload_skill'):
            skill=resource(resources,'skill_instances',request['skill']);reference=skill['meta']['reference']
            if operation=='unload_skill':
                self.loaded_skills.pop(ref_key(reference),None)
                self.emit(context,'skill_unloaded',skill=reference)
                return None,{},'Skill instance unloaded'
            if not skill_is_enabled(resources,reference):raise ValueError('Enable the canonical skill instance before loading')
            definition=resource(resources,'skill_definitions',skill['definition'])
            task=resource(resources,'tasks',definition['task'])
            self._ensure_scene(context,dict(request,scene=task['scene']))
            if skill.get('model') is not None and skill['model']!=self.model_ref:
                raise ValueError('Load the skill model version before loading this skill instance')
            self.loaded_skills[ref_key(reference)]=json_copy(skill)
            self.emit(context,'skill_loaded',skill=reference,model=skill.get('model'))
            return None,dict(scene=self.scene_ref,model=skill.get('model')),'Skill resources verified and resident'
        if operation=='load_scene':
            self.load_scene(context,resource(resources,'scenes',request['scene']))
            return None,dict(scene=self.scene_ref,resident=True),'Scene prepared and resident'
        if operation=='unload_model':
            if self.runtime:
                if self.role=='rl':
                    for route in ('module/pause','module/unload'):
                        receipt=self.runtime.request(route,{})
                        if isinstance(receipt,dict) and (receipt.get('ok') is False or receipt.get('success') is False):
                            raise RuntimeError('Native model unload rejected: '+str(receipt.get('error') or receipt.get('message') or route))
                    def released():
                        state=self.snapshot();operation=state.get('module_operation') or {}
                        if operation.get('phase')=='failed':raise RuntimeError(operation.get('error') or 'Native module unload failed')
                        modules=self.runtime.modules
                        return (not self.runtime.running and not modules.active and modules.session is None
                            and not modules.future)
                    self.wait(released,timeout=30,message='Waiting for native model resources to unload')
                else:
                    self.runtime.request('policy/stop',{})
                    self.runtime.request('workflow/model/unload',{})
            previous=self.model_ref;self.model_ref=None;self.model=None
            self.emit(context,'unloaded',scene=False,model=previous)
            return None,{},'Model worker unloaded'
        if operation in ('validate_dataset','clean_dataset','publish_dataset','train_act'):
            return self.dataset_operation(context)
        if operation=='native_operation' and parameters.get('operation')=='calibrate_physics':
            from physics_calibration import (
                DEFAULT_PROFILES_DIR,
                PhysicsCalibrationProfile,
                build_demo_reference_traces,
                calibrate_profile,
            )
            robot_hint=str(parameters.get('robot') or '').strip().lower()
            if not robot_hint:
                robot_hint='g1_23dof' if 'g1' in str(request.get('robot_id') or '').lower() else 'dora_max'
            robot_key='g1_23dof' if 'g1' in robot_hint else 'dora_max'
            self.emit(context,'progress',progress=0.15,message=f'Loading nominal physics profile ({robot_key})')
            nominal=PhysicsCalibrationProfile.load_json(DEFAULT_PROFILES_DIR/f'{robot_key}_nominal.json',verify_sha256=True)
            chassis_trace,arm_traces=build_demo_reference_traces(nominal)
            self.emit(context,'progress',progress=0.5,message=f'Running bounded LM chassis & arm calibration ({robot_key})')
            calibrated,report=calibrate_profile(
                nominal,
                chassis_trace=chassis_trace,
                arm_traces=arm_traces,
                new_version=f'{nominal.profile_version}-simcal.1',
                evidence_class='SIM_CALIBRATED',
                parameter_source='sim_calibrated',
                source_uri=f'studio://{robot_key}/{context["job_id"]}',
            )
            out_dir=self.root/'calibrations'/identifier(context['job_id'])
            bundle=report.save_bundle(out_dir,calibrated)
            evidence=dict(
                report.to_dict(),
                bundle={k:str(v) for k,v in bundle.items()},
                nexus_controller_joints=len(calibrated.to_nexus_controller_overrides()),
            )
            reductions=', '.join(f"{m.channel}: -{m.rmse_reduction_pct:.1f}%" for m in report.channel_metrics)
            return report.passed,evidence,f'Physics calibration ({robot_key}) finished: {reductions}'
        if operation=='native_operation' and parameters.get('operation')=='export_edge_onnx':
            from studio_edge_export import SUPPORTED_SOCS,export_studio_policy_to_edge_onnx
            model=resource(resources,'models',request.get('model'))
            ckpt=Path(model['path'])
            opset=int(parameters.get('opset',14))
            soc_arg=str(parameters.get('soc_version','both'))
            socs=SUPPORTED_SOCS if soc_arg=='both' else (soc_arg,)
            self.emit(context,'progress',progress=0.2,message=f'Exporting {ckpt.name} to static ONNX (opset {opset})')
            out_dir=self.root/'edge-exports'/identifier(context['job_id'])
            summary=export_studio_policy_to_edge_onnx(
                ckpt,
                out_dir,
                model_id=str(model['meta']['reference']['id']).replace('-','_'),
                opset=opset,
                soc_versions=socs,
            )
            parity=summary.get('parity') or {}
            msg=(
                f"Edge ONNX export ({summary['model_id']}, opset {opset}) "
                f"parity max_abs_err={parity.get('max_abs_err')} -> {out_dir}"
            )
            return bool(summary.get('passed')),summary,msg
        if (operation=='native_operation' and parameters.get('operation')=='prepare_task_initial_state'
                and (self.runtime is None or self.scene_ref!=request.get('scene'))):
            raise ValueError('Load the exact task scene before explicit task preparation')
        self._ensure_scene(context,request)
        runtime=self.runtime
        if self.role=='rl' and getattr(self,'scene_materialization',{}).get('custom_environment') and operation in ('load_model','run_model','test_model','invoke_skill','train_rl'):
            raise ValueError('Pinned RL workers cannot execute custom scene geometry; explicitly load the flat preset version')
        if operation=='load_model':
            model=resource(resources,'models',request['model'])
            from studio_models import identify, VISUAL_POLICY_PROVIDERS
            provider,manifest=identify(model['path'])
            if provider in VISUAL_POLICY_PROVIDERS:
                task=resource(resources,'tasks',request.get('task'))
                native=self.bind_task(context,task,model_manifest=manifest)
                runtime.request('studio/act/load',dict(checkpoint=model['path'],task=native,
                    device=parameters.get('device','cpu'),parameters=parameters))
                def ready():
                    policy=self.snapshot().get('policy') or {}
                    if policy.get('status')=='failed':raise RuntimeError(policy.get('error',f'{provider} loading failed'))
                    return policy if policy.get('status')=='ready' else None
                resident=self.wait(ready,message=f'Loading official LeRobot {provider.upper()} policy')
            else:
                # The original module registry and adapters retain their own
                # preparation, contract and controller admission checks.
                native_module=None;load_operation=None
                if parameters.get('native_model_id'):
                    runtime.request('workflow/model/load',dict(id=parameters['native_model_id'],options=parameters.get('options',{})))
                elif provider=='smolvla':
                    task=resource(resources,'tasks',request.get('task'))
                    native=self.bind_task(context,task,model_manifest=manifest)
                    runtime.request('studio/smolvla/load',dict(checkpoint=model['path'],task=native,source_task=manifest['task'],device=parameters.get('device','cpu'),n_action_steps=parameters.get('n_action_steps')))
                else:
                    module='studio-model-'+hashlib.sha256(ref_key(model['meta']['reference']).encode()).hexdigest()[:20]
                    package,reused=native_model_package(runtime,model,module)
                    if not reused:
                        imported=runtime.request('module/import',dict(path=str(package)))
                        import_id=imported.get('operation_id') if isinstance(imported,dict) else None
                        if not import_id:raise RuntimeError('Native module import did not return an operation ID')
                        def imported_package():
                            op=self.snapshot().get('module_operation') or {}
                            if op.get('id')!=import_id:return None
                            if op.get('phase')=='failed':raise RuntimeError(op.get('error','Native module import failed'))
                            return op if op.get('kind')=='import' and op.get('phase')=='completed' else None
                        self.wait(imported_package,message='Importing native model package')
                    runtime.request('module/enable',dict(id=module,enabled=True))
                    accepted=runtime.request('module/load',dict(id=module))
                    load_operation=accepted.get('operation_id') if isinstance(accepted,dict) else None
                    if not load_operation:raise RuntimeError('Native module load did not return an operation ID')
                    native_module=module
                def ready():
                    state=self.snapshot();policy=state.get('policy') or {};module=state.get('module_session') or {};op=state.get('module_operation') or {}
                    if native_module is not None:
                        if op.get('id')!=load_operation:return None
                        if op.get('phase')=='failed':raise RuntimeError(op.get('error','Native module load failed'))
                        if module.get('id')!=native_module:return None
                        if module.get('phase')=='failed':raise RuntimeError(module.get('error','Native model failed to become ready'))
                        return module if op.get('kind')=='load' and op.get('phase')=='completed' and module.get('phase')=='ready' else None
                    if policy.get('status')=='failed' or op.get('phase')=='failed':raise RuntimeError(policy.get('error') or op.get('error','Model load failed'))
                    return policy if policy.get('status')=='ready' else module if module.get('phase')=='ready' or module.get('status')=='ready' else None
                resident=self.wait(ready,message='Loading selected native provider')
            self.model_ref=model['meta']['reference'];self.model=model
            self.emit(context,'model_loaded',model=self.model_ref)
            return None,dict(resident=resident,provider=provider),'Model loaded; no execution started'
        if operation in ('run_model','test_model','invoke_skill'):
            if operation=='invoke_skill':
                skill=resource(resources,'skill_instances',request['skill'])
                if not skill_is_enabled(resources,request['skill']):raise ValueError('Skill is disabled by its canonical activation gate')
                if ref_key(skill['meta']['reference']) not in self.loaded_skills:raise ValueError('Explicitly load the skill instance first')
                definition=resource(resources,'skill_definitions',skill['definition'])
                task=resource(resources,'tasks',definition['task'])
                if task['scene']!=self.scene_ref:raise ValueError('Load the skill exact scene version before invocation')
                native=(task.get('configuration') or {}).get('native_operation')
                if native:
                    if native in ('prepare_fixed_example','prepare_task_initial_state'):
                        raise ValueError('Fixed-example scene preparation cannot be invoked as a skill')
                    nested=json_copy(context);nested['request'].update(operation='native_operation',parameters=dict(operation=native,arguments=parameters.get('arguments',skill.get('arguments',{}))))
                    return self.execute(nested)
                if skill.get('model')!=self.model_ref:raise ValueError('Explicitly load this skill model first')
            else:
                if request.get('model')!=self.model_ref:raise ValueError('Explicitly load the selected model first')
                task=resource(resources,'tasks',request.get('task')) if request.get('task') else None
            if operation=='test_model' and self.model and not runtime.policy:
                from studio_models import identify
                provider,manifest=identify(self.model['path'])
                if provider=='native':
                    from native_ppo_profiles import for_metadata
                    spec=for_metadata(manifest);config=dict(parameters,backend='zealot-nexus',profile=spec.runner,checkpoint=self.model['path'])
                    config.setdefault('command',manifest.get('command'))
                    from environment_catalog import environment_contract,load_environment
                    config['environment_contract']=environment_contract(load_environment('flat'))
                    runtime.request('module/pause',{})
                    reports=[]
                    for seed in config.pop('seeds',[config.get('seed',42)]):
                        reports.append(self._native_job(context,'locomotion_test',dict(config,seed=seed)))
                    evaluations=[item['reports'].get('evaluation',{}) for item in reports]
                    outcomes=[]
                    for evaluation in evaluations:
                        for row in evaluation.get('results',[]):
                            if type(row.get('success')) is bool:outcomes.append(row['success'])
                    return all(outcomes) if outcomes else None,dict(native_evaluations=reports),'Native batch evaluation finished; inspect measured per-trial quality'
            if runtime.policy:
                if task:self.bind_task(context,task,model_manifest=__import__('studio_models').identify(self.model['path'])[1])
                if self.task is None:raise ValueError('Select the frozen task version before running')
                episodes=parameters.get('episodes',1);seed=parameters.get('seed',42);reset=parameters.get('reset_before_test',False)
                if type(episodes) is not int or not 1<=episodes<=100:raise ValueError('episodes must be an integer in 1..100')
                if type(seed) is not int or not 0<=seed<=2**32-episodes:raise ValueError('Evaluation seed range must fit uint32')
                if type(reset) is not bool:raise ValueError('reset_before_test must be boolean')
                if operation!='test_model' and (episodes!=1 or reset):raise ValueError('Run/skill uses the current world; explicit per-episode initialization belongs to model testing')
                if episodes>1 and not reset:raise ValueError('Multiple model test episodes require explicit reset_before_test=true for every episode')
                if episodes!=1 and runtime.policy.execution.get('diagnostic_only'):
                    raise ValueError('Single-episode model scope permits only one fixed-initial trial')
                if 'timeout_sim_s' in parameters:raise ValueError('Model test timeout is frozen in Task.conditions; save/select the intended task version')
                trials=[]
                try:
                    for index in range(episodes):
                        self.check()
                        runtime.request('studio/policy/run',dict(task=self.task,seed=seed+index,index=index,
                            reset_before_test=reset,assembly_skill=operation=='invoke_skill'))
                        outcome=json_copy(self._wait_policy_outcome(context,runtime))
                        trial=dict(index=index,seed=seed+index,reset_before_test=reset,assessment=outcome)
                        trial['record_path']=self._record_policy_trial(context,trial)
                        trials.append(trial)
                        self.emit(context,'progress',progress=(index+1)/episodes,message=f'Measured model test episodes: {index+1}/{episodes}')
                except InterruptedError as error:
                    error.evidence=dict(getattr(error,'evidence',{}),completed_episodes=len(trials),requested_episodes=episodes,trials=trials)
                    raise
                measured=[trial['assessment'].get('success') for trial in trials]
                assessed=all(type(value) is bool for value in measured)
                success=all(measured) if assessed else None
                rate=sum(measured)/len(measured) if assessed else None
                assessment=trials[0]['assessment'] if episodes==1 else dict(success=success,success_rate=rate,episodes=len(trials))
                evidence=dict(assessment=assessment,trials=trials,success_rate=rate,requested_episodes=episodes,completed_episodes=len(trials),
                    initialization='explicit-reset-each-episode' if reset else 'current-world',
                    source_task=self.task.get('studio_model_source_task'),effective_task=self.task,
                    execution=runtime.policy.execution,teacher_fallback=False,simulation_only=True)
                passed=sum(1 for value in measured if value is True)
                summary=(f'Measured {passed}/{len(trials)} episodes passed ({rate*100:.0f}%)' if assessed and trials
                    else 'Model trials completed with measured per-episode outcomes')
                return success,evidence,summary
            runtime.request('workflow/model/run',{})
            def done():
                state=self.snapshot();session=state.get('module_session') or {}
                if session.get('phase') in ('failed','error'):raise RuntimeError(session.get('error','Module failed'))
                return session if session.get('phase') in ('completed','stopped') else None
            session=self.wait(done,timeout=1800,message='Native model execution is active')
            return session.get('success'),dict(module_session=session),'Native model execution ended'
        if operation=='collect':
            task=resource(resources,'tasks',request['task']);native=self.bind_task(context,task)
            from studio_capture import prepare_capture_plan,is_auto_capture_done
            existing=runtime.store.episodes(native['id']);baseline={episode['id'] for episode in existing}
            controller=self.snapshot().get('controller')
            prepared=prepare_capture_plan(native,parameters,capture_id=context['job_id'],existing_episodes=existing,
                external_controller=controller if controller!='manual' else None)
            if prepared['effective_task']!=native:raise ValueError('Capture planning cannot rewrite a frozen task')
            plan=prepared['plan'];folder=self.root/'capture-plans'
            if folder.is_symlink() or folder.is_junction():raise ValueError('Linked capture plan output is unsupported')
            folder.mkdir(parents=True,exist_ok=True)
            path=folder/(identifier(context['job_id'])+'.json')
            if path.exists():raise ValueError('Capture plans are immutable; start a new job')
            atomic_json(path,plan)
            operation_id=None;stopped=False;final_result=None
            def done():
                nonlocal stopped,final_result
                state=self.snapshot();state.update(runtime.request('studio/capture/status',{}))
                if state.get('error'):raise RuntimeError(state['error'])
                if operation_id:
                    final_result=runtime.request('agent/result',dict(operation_id=operation_id,task_id=native['id']))
                    state=dict(state,capture_result=final_result)
                if is_auto_capture_done(state,baseline,plan):
                    state=self._drain_capture(runtime);stopped=True
                if (not state.get('collection') and not state.get('collection_stopping')
                        and state.get('episode') is None and (state.get('sampling') or {}).get('phase')=='idle'
                        and (plan['method']!='agent' or stopped)):
                    return state
                return None
            try:
                runtime.request('studio/capture/plan',dict(plan=plan))
                for route,payload in prepared['start_commands']:
                    accepted=runtime.request(route,payload)
                    if route=='agent/start':operation_id=accepted['operation_id']
                state=self.wait(done,timeout=86400,message='Capture active; automatic target or explicit End waits for durable saved frames')
            except Exception as error:
                try:
                    runtime.request('studio/capture/abort',{})
                    state=self._drain_capture(runtime)
                except Exception as stop_error:
                    previous=self.model_ref
                    try:self._close_runtime();self.emit(context,'unloaded',scene=True,model=previous)
                    except Exception:
                        self.stop.set()
                        raise RuntimeError(str(error)+'; capture stop unconfirmed; restart the Studio worker: '+str(stop_error)) from error
                if isinstance(error,InterruptedError):
                    error.evidence=dict(getattr(error,'evidence',{}),capture_plan=plan,capture_plan_path=str(path))
                raise
            if operation_id:final_result=runtime.request('agent/result',dict(operation_id=operation_id,task_id=native['id']))
            if runtime.store.task(native['id'])!=native:raise RuntimeError('Frozen capture task changed during execution')
            episodes=[episode for episode in state.get('episodes',[]) if episode.get('task',{}).get('id')==native['id'] and episode.get('status')=='saved']
            new=[episode for episode in episodes if episode['id'] not in baseline]
            receipt=dict(plan=plan,plan_path=str(path),native_task_id=native['id'],source_task_unchanged=True,
                baseline_episode_ids=sorted(baseline),new_episode_ids=[episode['id'] for episode in new],
                new_successful_episode_ids=[episode['id'] for episode in new if episode.get('success') is True],
                automatic_stop=stopped,producer_result=final_result,writer_phase=(state.get('sampling') or {}).get('phase'))
            if episodes:
                reference=dict(id='capture-'+context['job_id'],version=1)
                self.emit(context,'dataset',dataset=dict(meta=dict(reference=reference,name=task['meta']['name']+' captures',description='Raw simulation captures; review and validation required'),
                    task=task['meta']['reference'],contract=task['contract'],path=str(runtime.root),episodes=len(episodes),validation='unvalidated'))
            return None,dict(episodes=episodes,capture_receipt=receipt),'Capture stopped after durable finalization; review and validation remain separate'
        if operation=='train_rl':
            if getattr(self,'scene_materialization',{}).get('custom_environment'):
                raise ValueError('RL native tasks support only their pinned flat environment; custom geometry is preview-only')
            task=resource(resources,'tasks',request['task'])
            config=copy.deepcopy(task.get('configuration') or {});config.update(parameters)
            config.setdefault('backend','zealot-nexus');config.setdefault('profile','zealot-g1-stand23')
            from environment_catalog import environment_contract,load_environment
            config.setdefault('environment_contract',environment_contract(load_environment('flat')))
            runs=[]
            seeds=config.pop('seeds',[config.get('seed',231129)])
            if not isinstance(seeds,list) or not 1<=len(seeds)<=32:raise ValueError('RL batch needs 1..32 explicit seeds')
            for seed in seeds:
                evidence=self._native_job(context,'locomotion_train',dict(config,seed=seed))
                receipt=evidence['reports'].get('checkpoint')
                if receipt:
                    checkpoint=Path(receipt['directory'])/receipt['artifact']
                    # Each actual native worker has its own immutable model ID.
                    model_context=dict(context,job_id=context['job_id']+'-'+evidence['native_job']['id'])
                    evidence['model']=self.publish_model(context,checkpoint,task['contract'],step=receipt.get('training_step'),provenance=evidence)
                runs.append(evidence)
            return None,dict(native_runs=runs),'Native RL training batch completed; model quality requires evaluation'
        if operation=='native_operation':
            name=parameters.get('operation','home')
            if name=='prepare_task_initial_state':
                if parameters.get('confirmed_task_initial_state') is not True:
                    raise ValueError('Confirm the explicit task initial-state reset first')
                if self.model_ref is not None or runtime.policy is not None or self.loaded_skills:
                    raise ValueError('Unload all models and skills before task initial-state preparation')
                task=resource(resources,'tasks',request.get('task'))
                scene=resource(resources,'scenes',task['scene'])
                device=resource(resources,'devices',scene['principal_device'])
                if (request.get('scene')!=task['scene'] or self.scene_ref!=task['scene']
                        or request.get('robot_id')!=scene['principal_device']['id']
                        or task['contract']!=scene['contract'] or task['contract']!=device['contract']
                        or task['contract']['robot_profile']!='g1-23dof-rev-1-0-dex1-3cam-candidate-v1'
                        or task['contract']['base_mode']!='fixed'
                        or (task.get('configuration') or {}).get('native_operation')):
                    raise ValueError('Task preparation requires its exact adapted fixed G1 scene and principal device')
                native=self.bind_task(context,task)
                result=runtime.request('studio/task/prepare_initial_state',dict(task=native,parameters=parameters))
                result.update(task=task['meta']['reference'],scene=task['scene'],device=scene['principal_device'])
                return None,result,'Task first example prepared; no teacher, policy or task execution'
            if name=='prepare_fixed_example':
                if self.model_ref is not None or runtime.policy is not None or self.loaded_skills:
                    raise ValueError('Unload the current model and skills before explicit fixed-example preparation')
                from studio_models import identify,validate
                from studio_fixed_example import require_fixed_example
                model=resource(resources,'models',request.get('model'))
                provider,manifest=identify(model['path'])
                if provider!='act':raise ValueError('Fixed-example preparation requires an ACT diagnostic model')
                require_fixed_example(manifest,parameters)
                task=resource(resources,'tasks',request.get('task'))
                if task['scene']!=self.scene_ref:
                    raise ValueError('Load the selected fixed-example task exact scene version before preparation')
                native=self.bind_task(context,task,model_manifest=manifest)
                validate(model['path'],runtime.sim.digest,native,parameters)
                result=runtime.request('studio/task/prepare_fixed_example',dict(task=native,manifest=manifest,parameters=parameters))
                result.update(task=task['meta']['reference'],model=model['meta']['reference'])
                return None,result,'Fixed diagnostic scene prepared; no task execution or success assessment'
            if name=='reset_scene':
                result=runtime.request('home',{})
                previous=self.model_ref;self.model_ref=None;self.model=None;self.loaded_skills.clear()
                self.emit(context,'unloaded',scene=False,model=previous)
            elif name=='home':result=runtime.request('studio/home',{})
            else:result=runtime.request('native/execute',dict(operation=name,arguments=parameters.get('arguments',{})))
            if name in ('move_end_effector','home'):
                # Publish after this dispatch on the same owner queue. Without
                # this barrier a back-to-back command can read the preceding
                # motion's completed snapshot before its own running state.
                runtime.request('studio/snapshot',{})
                def done():
                    state=self.snapshot();native=state.get('native_operation') or {}
                    if native.get('phase')=='cancelled':raise InterruptedError(native.get('message','Native motion cancelled'))
                    if native.get('phase')=='failed' and (name!='home' or state.get('error')):
                        raise RuntimeError(state.get('error') or native.get('message','Native motion failed'))
                    return native if native.get('phase') in ('completed','failed') else None
                result=self.wait(done,timeout=120,message='Waiting for measured end-effector convergence')
            observed=(result['phase']=='completed' if name in ('home','move_end_effector')
                and result.get('phase') in ('completed','failed') else None)
            evidence=dict(result,assessment=dict(success=observed,operation=name,source='measured-native-operation',
                observed_completion=observed is True))
            return observed,evidence,('Native operation reached measured completion' if observed is True else
                result.get('message','Native operation failed measured completion') if observed is False else
                'Native command acknowledged; no measured completion outcome')
        if parameters.get('runtime_operation'):
            # Typed Studio operations can expose the complete original business
            # surface through an explicit route, without a second GUI process.
            route=parameters['runtime_operation']
            allowed=('workflow/','module/','operator/','orchestration/','episode/','collection/','view')
            if not route.startswith(allowed):raise ValueError('Unsupported engine route')
            result=runtime.request(route,parameters.get('payload',{}))
            return None,result,'Engine request acknowledged; inspect returned operation state'
        raise ValueError('Operation is not configured for the selected engine: '+operation)

    def dataset_operation(self,context):
        request=context['request'];parameters=request.get('parameters') or {}
        dataset=resource(context['resources'],'datasets',request['dataset'])
        # DatasetRecord.path is a portable workbench data directory, never an
        # implicit sibling checkout. Every release retains its raw-file hashes.
        directory=Path(dataset['path']).resolve(strict=True)
        from data_releases import DataWorkspace
        from dataset import Store
        operation=request['operation'];release=parameters.get('release_id')
        task_reference=dataset['task']
        task_id=parameters.get('task_id') or 'studio-'+hashlib.sha256(ref_key(task_reference).encode()).hexdigest()[:32]
        bundle=(directory/'training-spec.json').is_file()
        if bundle:
            spec=json.loads((directory/'training-spec.json').read_text(encoding='utf-8'));task_id=spec['task']['id']
        elif not (directory/'tasks'/(task_id+'.json')).is_file():
            tasks=list((directory/'tasks').glob('*.json'))
            if len(tasks)==1:task_id=tasks[0].stem
            else:raise ValueError('Dataset needs an unambiguous frozen task binding; select the captured task version')
        if not release:
            candidates=list((directory/('workbench-data/datasets' if bundle else 'datasets')).glob('*.json'))
            named=[path for path in candidates if path.stem==dataset['meta']['reference']['id']]
            if len(named)==1:release=named[0].stem
            elif len(candidates)==1 and (bundle or operation!='validate_dataset'):release=candidates[0].stem
        if operation=='clean_dataset':
            if bundle:raise ValueError('Imported released bundles are immutable; curate original captures and publish a new version')
            if parameters.get('episode_id'):
                reviews=[DataWorkspace(directory).review_episode(parameters['episode_id'],parameters['review'])]
            else:
                selection=parameters.get('episode_selection') or {};reviews=[]
                included=set(selection.get('include',[]));excluded=set(selection.get('exclude',[]))
                if included & excluded:raise ValueError('Episode cannot be both included and excluded')
                if not included and not excluded:raise ValueError('Select included/excluded episodes before saving curation')
                workspace=DataWorkspace(directory)
                for episode_id in sorted(included|excluded):
                    reviews.append(workspace.review_episode(episode_id,dict(decision='accepted' if episode_id in included else 'rejected',notes='Studio explicit episode selection',reason_codes=['other'])))
            return None,dict(reviews=reviews),'Review versions saved; original capture bytes unchanged'
        if operation=='validate_dataset':
            if bundle:
                from studio_training import BundleDataset
                frozen=BundleDataset(directory,release_id=release)
                return True,dict(valid=True,verified_files=frozen.verified_files,dataset_release_sha256=frozen.release['release_sha256'],
                    release_id=frozen.release['id'],episodes=[dict(id=eid,status=entry['header'].get('status'),frames=entry['header']['frames'],review=entry['review'],
                        path=str(directory/'workbench-data/episodes'/eid),cameras={camera:str(directory/'workbench-data/episodes'/eid/(f"{entry['review']['frame_range'][0]:06d}-{camera}.png")) for camera in frozen.camera_names}) for eid,entry in frozen.release['episodes'].items()],
                    samples={key:sum(len(frozen.frames[eid]) for eid in ids) for key,ids in frozen.splits.items()}),'Imported bundle checksums and frozen training contracts validated'
            workspace=DataWorkspace(directory)
            result=workspace.validate_release(release,cancelled=self.cancel.is_set) if release else Store(directory).validate(task_id,cancelled=self.cancel.is_set)
            episodes=Store(directory).episodes(task_id)
            if release:
                frozen=workspace.release(release)['episodes']
                available={episode['id']:episode for episode in episodes}
                missing=set(frozen)-set(available)
                if missing:raise ValueError('Published dataset episodes missing from raw captures: '+', '.join(sorted(missing)))
                if set(result['episode_sha256'])!=set(frozen):
                    missing=set(frozen)-set(result['episode_sha256']);extra=set(result['episode_sha256'])-set(frozen)
                    raise ValueError('Published dataset episode IDs differ from validation evidence; missing: '+', '.join(sorted(missing))+'; unexpected: '+', '.join(sorted(extra)))
                # Use the same frozen header/review schema as imported bundles;
                # later raw captures or curation cannot enlarge this release.
                episodes=[entry['header'] for entry in frozen.values()]
                reviews={eid:entry['review'] for eid,entry in frozen.items()}
            else:reviews={review['episode_id']:review for review in workspace.reviews()}
            result['episodes']=[dict(id=episode['id'],status=episode.get('status'),frames=episode.get('frames'),review=reviews.get(episode['id']),path=str(directory/'episodes'/episode['id']),
                cameras={camera:str(directory/'episodes'/episode['id']/('000000-'+camera+'.png')) for camera in ('head','left_wrist','right_wrist') if (directory/'episodes'/episode['id']/('000000-'+camera+'.png')).is_file()}) for episode in episodes]
            result['release_id']=release
            return bool(result['valid']),result,'Dataset validation completed'
        if operation=='publish_dataset':
            if bundle:raise ValueError('This imported bundle is already an immutable published version')
            parameters=dict(parameters,task_id=task_id)
            selection=parameters.pop('episode_selection',{}) or {}
            if selection.get('include'):parameters['episode_ids']=selection['include']
            result=DataWorkspace(directory).build_release(parameters,cancelled=self.cancel.is_set)
            published=json_copy(dataset);published['meta']['reference']=dict(id=result['id'],version=1)
            published['meta']['name']=result['title'];published['episodes']=result['episode_count'];published['validation']='validated'
            self.emit(context,'dataset',dataset=published)
            return None,result,'Immutable dataset release published'
        if operation=='train_act':
            from studio_training import run_training
            from studio_dataset_pipeline import prepare_training_bundle
            input_receipt=prepare_training_bundle(dataset,self.root/'training-inputs'/context['job_id'],
                release_id=parameters.get('release_id') or None,cancelled=self.cancel.is_set,
                progress=lambda message:self.emit(context,'progress',progress=None,message=message))
            output=self.root/'training'/context['job_id']
            training_parameters=dict(parameters,release_id=input_receipt['release_id'])
            try:
                result=run_training(input_receipt['bundle_path'],output,training_parameters,
                    lambda message:self.emit(context,'progress',progress=None,message=message),self.cancel)
            except InterruptedError as error:
                error.evidence=dict(getattr(error,'evidence',{}),input_receipt=input_receipt)
                raise
            result=dict(result,input_receipt=input_receipt)
            self.publish_model(context,result['checkpoint'],dataset['contract'],step=result['training_step'],provenance=result)
            provider_label=str(training_parameters.get('provider','act')).upper()
            return None,result,f'Official {provider_label} training completed; quality remains unassessed'
        raise ValueError('Unknown dataset operation')

    def control(self,command):
        if command.get('protocol_version')!=1:raise ValueError('Unsupported control protocol')
        context=self.context
        if context is None or command['job_id']!=context['job_id'] or command['generation']!=context['generation']:
            raise ValueError('Control targets a retired job generation')
        runtime=self.runtime
        control=command['control']
        if control=='cancel':
            if not self.active or self.active['job_id']!=command['job_id'] or self.active['generation']!=command['generation']:
                raise ValueError('No active operation owns this cancellation target')
            # Resident run cancellation has an explicit stop acknowledgement.
            # Learners/capture retain their separate checkpoint/drain protocol.
            if (runtime is not None and context.get('request',{}).get('operation')=='run_model'
                    and not runtime.jobs.process and not runtime.collection):
                evidence=dict(cancellation_requested=True,stop_confirmed=False)
                failure=None
                try:
                    receipt=runtime.request('studio/stop',{})
                    evidence['stop_receipt']=json_copy(receipt)
                    if not isinstance(receipt,dict) or receipt.get('stopped') is not True:
                        raise ResidentStopUnconfirmed('Owner did not confirm stopped model control')
                    evidence['stop_confirmed']=True
                except Exception as error:
                    failure=error;evidence['stop_error']=str(error)
                with self.context_lock:
                    if self.active is not context:
                        raise ValueError('Cancellation target ended before its stop receipt')
                    self.cancel_receipt=dict(job_id=context['job_id'],generation=context['generation'],evidence=evidence)
                    self.cancel.set()
                if failure is not None:
                    error=ResidentStopUnconfirmed('Resident model cancellation stop remains unconfirmed: '+str(failure))
                    error.evidence=evidence
                    raise error from failure
                self.emit(command,'progress',progress=None,message='Owner confirmed stopped model control; awaiting terminal cancellation')
                return
            self.cancel.set()
            if runtime is not None:
                if runtime.jobs.process:runtime.request('job/cancel',{})
                if runtime.collection:runtime.request('collection/stop',{})
                elif runtime.running:runtime.request('studio/stop' if getattr(runtime,'studio_home',None) else 'pause',{})
            message='Cancellation requested; waiting for engine acknowledgement'
        else:
            if runtime is None:raise ValueError('No resident engine')
            operations={'pause':('pause',{}),'resume':('run',{}),'home':('studio/home',{}),'reset':('home',{}),
                'capture_start':('episode/begin',{}),'capture_stop':('episode/end',{'keep':True}),
                'capture_save':('episode/end',{'keep':True}),'capture_discard':('episode/end',{'keep':False}),
                'end':('collection/stop',{}),'unload':('policy/stop',{})}
            route,payload=operations[control]
            result=runtime.request(route,payload);message=result.get('message','Engine control acknowledged')
            if control in ('reset','unload') and self.model_ref:
                previous=self.model_ref;self.model_ref=None;self.model=None
                self.emit(command,'unloaded',scene=False,model=previous)
        self.emit(command,'progress',progress=None,message=message)

    def _frame_loop(self):
        last=None
        while not self.stop.wait(.05):
            context=self.context;runtime=self.runtime
            if context is None or runtime is None or not runtime.ready.is_set():continue
            try:
                state=self.snapshot()
                if state.get('phase')=='failed':continue
                stamp=(context['job_id'],state.get('sequence'),state.get('sim_time'),getattr(runtime,'snapshot_revision',0))
                if stamp==last:continue
                folder=self.root/'display'/(str(runtime.identity['pid'])+'-'+self.role);folder.mkdir(parents=True,exist_ok=True)
                interest=folder/'view-interest'
                try:
                    if time.time()-interest.stat().st_mtime<2.:runtime._display_interest=time.perf_counter()
                except FileNotFoundError:pass
                cameras={}
                with runtime.lock:images=dict(runtime.images)
                for name in ('overview','head','left_wrist','right_wrist'):
                    value=images.get(name)
                    if value is None:continue
                    if hasattr(value,'png'):value=value.png()
                    if isinstance(value,bytes) and value.startswith(b'\x89PNG'):
                        path=folder/(name+'.png');pending=path.with_suffix('.pending');pending.write_bytes(value);replace_display_file(pending,path,self.stop)
                        cameras[name]=str(path)
                native=state.get('native_operations',[])
                names=[]
                if self.role=='manipulation':
                    names=['home','reset','pause']
                    if any(item['id']=='move_end_effector' and item.get('available') for item in native):names+=['ee_move','ee_rotate']
                scene=dict(snapshot=state,simulation_only=True,capabilities=dict(native_operations=names,
                    capture_controls=['capture_start','capture_stop','capture_save','capture_discard','end'] if self.role=='manipulation' else [],
                    skill_pause=bool(self.runtime and not state.get('episode'))))
                publication=runtime.display_publication
                with publication.condition:
                    publication.reader_until=time.perf_counter()+2
                    identity=copy.deepcopy(publication.identity);recipe=publication.recipe;pose=publication.pose
                if identity and recipe and pose:
                    recipe_path=folder/'recipe.json';pose_path=folder/'pose.bin'
                    identity.update(recipe_path=str(recipe_path),pose_path=str(pose_path),interest_path=str(interest))
                    document=json.loads(recipe);document['identity']=identity
                    size,=struct.unpack_from('<I',pose);header=json.loads(pose[4:4+size]);header['identity']=identity
                    encoded=json.dumps(header,separators=(',',':'),allow_nan=False).encode()
                    exported=struct.pack('<I',len(encoded))+encoded+pose[4+size:]
                    atomic_json(recipe_path,document)
                    pending=pose_path.with_suffix('.pending');pending.write_bytes(exported);replace_display_file(pending,pose_path,self.stop)
                    scene.update(gpu_identity=identity,display_recipe_path=str(recipe_path),display_pose_path=str(pose_path))
                joints=state.get('joint_positions',{})
                if not isinstance(joints,dict):joints=dict(zip(state.get('joint_names',[]),joints))
                self.emit(context,'frame',frame=dict(generation=context['generation'],job_id=context['job_id'],
                    frame_index=int(state.get('sequence',0)),simulated_s=float(state.get('sim_time',0)),
                    source='live-simulation',cameras=cameras,joints=joints,scene=scene))
                last=stamp
            except Exception as error:
                # Display failures cannot manufacture or replace task outcomes.
                print('Studio frame publication: '+str(error),flush=True)

    def close(self):
        self.stop.set();self.cancel.set()
        # Cooperative learners observe cancel and publish a complete checkpoint
        # before their parent terminal event. Do not kill their owner first.
        self.executor.join(timeout=18)
        self._close_runtime()
        self.frames.join(timeout=2)
