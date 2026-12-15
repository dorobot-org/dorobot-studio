"""Transactional environment switching on the existing physics owner thread.

Accepting a load starts an operation. The old simulation remains available until
the replacement has loaded and passed its native preparation/reset check.
"""
import copy
import json
import time
import uuid

from environment_catalog import load_environment,list_environments,environment_contract,normalize_environment_contract,SAFE_WORKCELLS,LEGACY_WORKCELLS,UR3_HAND_E_BLOCKS
from dataset import atomic_json

DEFAULT_ENVIRONMENT='workshop-four-stations-realistic'


class Scenes:
    def __init__(self,runtime,selection=None):
        self.runtime=runtime;self.operation=None;self.pending=None;self.pending_profile=None;self.pending_robot=None;self.pending_task=None
        from robot_profiles import G1_ID
        self.initial_robot_profile_id=G1_ID
        self.preference=runtime.root/'scene-preference.json'
        chosen=DEFAULT_ENVIRONMENT
        role=getattr(runtime,'workspace',None)
        allowed={'rl':{'flat'},'manipulation':{'flat','g1-nearbench-blocks',UR3_HAND_E_BLOCKS,'workcell-garment','workcell-screw','workcell-weighing',*SAFE_WORKCELLS},
            'showcase':{'workshop-four-stations-realistic','workshop-four-stations'}}.get(role)
        self.catalog=list_environments(allowed)
        chosen={'rl':'flat','manipulation':'g1-nearbench-blocks'}.get(role,chosen)
        if selection is not None:
            chosen=selection['id']
            if allowed is not None and chosen not in allowed:raise ValueError('This scene belongs to another root workspace')
            if role=='manipulation':self.initial_robot_profile_id=selection['robot_profile_id']
            self.operation=dict(selection['operation'])
        else:
            try:
                saved=json.loads(self.preference.read_text(encoding='utf-8'))
                if allowed is not None and saved['id'] not in allowed:raise ValueError('Saved scene belongs to another root workspace')
                # Preference is a new session, not a frozen task/model load.
                chosen=saved['id']+'-safe-v2' if saved['id'] in ('workcell-garment','workcell-screw','workcell-weighing') else saved['id']
                if role=='manipulation':self.initial_robot_profile_id=saved.get('robot_profile_id',G1_ID)
            except FileNotFoundError:pass
        try:
            self.initial=load_environment(chosen)
            if role=='manipulation':
                from robot_profiles import require_runnable_profile
                from workcell_catalog import require_scene_robot
                require_scene_robot(self.initial_robot_profile_id,chosen)
                require_runnable_profile(self.initial_robot_profile_id)
        except (OSError,ValueError) as error:
            error.requested_environment_id=chosen
            error.requested_robot_profile_id=self.initial_robot_profile_id if role=='manipulation' else None
            raise

    @property
    def busy(self):return self.pending is not None or bool(self.operation and self.operation['phase'] in ('loading','preparing'))

    def task(self,document,observation_profile=None,robot_contract=None):
        r=self.runtime;contract=environment_contract(document)
        if getattr(r,'workspace',None) in ('rl','showcase'):return None
        if document['id'] in LEGACY_WORKCELLS:return None
        if document['id']=='flat':identifier='g1-nexus-reach-left'
        else:identifier=f"{document['id']}-reach-{contract['sha256'][:8]}"
        if robot_contract is not None:
            from robot_profiles import G1_ID
            if robot_contract['profile_id']!=G1_ID:
                identifier=identifier[:56]+'-robot-'+robot_contract['model_sha256'][:12]
        if robot_contract is not None and robot_contract['profile_id']=='dual-ur3-hande-3cam-candidate-v1':
            from ur3_hand_e_release import default_operation,require_task_operation
            from task_workflows import default_workflow
            operation=default_operation(document)
            identifier='ur3-hande-blocks-manual-'+operation['model_sha256'][:12]
            path=r.store.root/'tasks'/(identifier+'.json')
            if path.exists():require_task_operation(r.store.task(identifier),operation)
            else:r.store.save_task(identifier,'Hand-E blocks manual demonstration',
                'Use the two grippers to demonstrate moving the wooden block.',
                environment_contract=contract,workflow=default_workflow('freeform'),robot_contract=robot_contract,
                physics_contract=operation['physics_contract'],observation_profile=observation_profile,
                operation_contract=operation)
            return identifier
        def existing(key):
            path=r.store.root/'tasks'/(key+'.json')
            try:path.stat()
            except FileNotFoundError:return None
            return r.store.task(key)
        task=existing(identifier)
        if observation_profile is not None and task is not None:
            from scene_profiles import normalize_observation_contract,observation_contract
            requested=observation_contract(observation_profile)
            if normalize_observation_contract(task.get('observation_profile'))!=requested:
                identifier=identifier[:60]+'-obs-'+requested['visual_revision'][:8]
                task=existing(identifier)
        if task is not None and robot_contract is not None:
            from robot_contracts import require_robot_match
            require_robot_match(task,{'robot_contract':robot_contract},verify_model=True)
        if task is None:
            if document['id'].startswith('workcell-'):
                from task_workflows import default_workflow
                r.store.save_task(identifier,f"{document['title']['en']} · demonstration",'Record a manual demonstration.',
                    environment_contract=contract,workflow=default_workflow('freeform'),robot_contract=robot_contract,**({'observation_profile':observation_profile} if observation_profile else {}))
                return identifier
            r.store.save_task(identifier,f"{document['title']['en']} · left-arm reach",
                'Move the left gripper to the red target.',environment_contract=contract,robot_contract=robot_contract,**({'observation_profile':observation_profile} if observation_profile else {}))
        return identifier

    def allowed(self):
        r=self.runtime
        if self.busy:return False,'A scene load is already in progress'
        if r.running:return False,'Pause the simulation before switching scenes'
        if r.store.active or getattr(r,'sampling_token',None):return False,'Finish or discard the active recording before switching scenes'
        if r.collection:return False,'Stop the capture session before switching scenes'
        if r.agent or r.replay or r.observer or r.policy or r.native_motion:return False,'Stop control, policy and replay before switching scenes'
        if r.modules.active or r.modules.future:return False,'Unload the task module before switching scenes'
        if r.lease and r.lease['until']>time.monotonic():return False,'Release external control before switching scenes'
        busy=r.jobs.busy() if callable(getattr(r.jobs,'busy',None)) else any(job['status']=='running' for job in r.jobs.list())
        if busy:return False,'Finish the background job before switching scenes'
        return True,''

    def command(self,operation,payload):
        if operation!='scene/load':raise ValueError('Unknown scene operation')
        if 'id' not in payload or set(payload)-{'id','observation_profile','robot_profile_id','task_id'}:raise ValueError('Scene loading requires a catalog id and optional observation/robot profile')
        from robot_profiles import G1_ID,require_runnable_profile
        robot=payload.get('robot_profile_id',getattr(getattr(self.runtime.sim,'robot_model',None),'profile',G1_ID))
        if getattr(self.runtime,'workspace',None) not in ('rl','showcase'):require_runnable_profile(robot)
        elif 'robot_profile_id' in payload:raise ValueError('Manipulation robot profiles belong to Manipulation')
        profile=payload.get('observation_profile')
        if 'observation_profile' in payload:
            from scene_profiles import SENSOR_PROFILES,observation_contract
            if profile not in SENSOR_PROFILES:raise ValueError('Unsupported scene observation_profile')
            if getattr(self.runtime,'workspace',None) in ('rl','showcase'):raise ValueError('Observation profile switching belongs to manipulation')
            observation_contract(profile)
        if payload['id'] not in {item['id'] for item in self.catalog}:raise ValueError('This scene belongs to another root workspace')
        document=load_environment(payload['id'])
        if getattr(self.runtime,'workspace',None) not in ('rl','showcase'):
            from workcell_catalog import require_scene_robot
            require_scene_robot(robot,document['id'])
        if payload.get('task_id') is not None:
            from robot_contracts import profile_id,resolve_robot_contract
            from scene_profiles import normalize_observation_contract
            task=self.runtime.store.task(payload['task_id'])
            resolve_robot_contract(task,verify_model=True)
            from robot_profiles import UR3_HAND_E_ID
            if robot==UR3_HAND_E_ID:
                from ur3_hand_e_release import require_task_operation,default_operation
                require_task_operation(task,default_operation(document))
            if profile is None:profile=normalize_observation_contract(task.get('observation_profile'))['id']
            if (profile_id(task)!=robot or normalize_environment_contract(task.get('environment_contract'))!=environment_contract(document)
                    or (profile is not None and normalize_observation_contract(task.get('observation_profile'))['id']!=profile)):
                raise ValueError('Task preparation differs from its frozen robot/scene/observation contract')
        allowed,reason=self.allowed()
        if not allowed:raise ValueError(reason)
        current_profile=getattr(getattr(self.runtime.sim,'scene_description',None),'observation_profile',None)
        current_robot=getattr(getattr(self.runtime.sim,'robot_model',None),'profile',G1_ID)
        if environment_contract(document)==self.runtime.sim.environment_contract and (profile is None or profile==current_profile) and robot==current_robot:
            if payload.get('task_id') is not None:self.runtime.task_id=payload['task_id']
            result=dict(message='This scene is already loaded',environment_contract=dict(self.runtime.sim.environment_contract))
            try:atomic_json(self.preference,dict(id=document['id'],robot_profile_id=robot))
            except OSError as error:result['preference_error']=str(error)
            return result
        self.operation=dict(id=uuid.uuid4().hex,target=document['id'],phase='queued',started=time.time())
        if profile is not None:self.operation['observation_profile']=profile
        self.operation['robot_profile_id']=robot
        self.pending=document;self.pending_profile=profile;self.pending_robot=robot;self.pending_task=payload.get('task_id')
        return dict(message='Scene load accepted; await operation completion',operation=copy.deepcopy(self.operation))

    def state(self):
        allowed,reason=self.allowed()
        return dict(scene_catalog=copy.deepcopy(self.catalog),scene_operation=copy.deepcopy(self.operation),
            scene_load_allowed=allowed,scene_load_blocked_reason=reason)

    def _phase(self,value):
        self.operation['phase']=value
        self.runtime.publish()

    def poll(self):
        if self.pending is None:return False
        r=self.runtime;document=self.pending;profile=self.pending_profile;robot=self.pending_robot;target_task=self.pending_task
        self.pending=None;self.pending_profile=None;self.pending_robot=None;self.pending_task=None;candidate=None
        try:
            self._phase('loading')
            from simulation import Simulation
            options={'observation_profile':profile} if profile is not None else {}
            if getattr(r,'workspace',None) not in ('rl','showcase') and hasattr(r,'create_scene'):options['robot_profile_id']=robot
            if hasattr(r,'create_scene'):candidate=r.create_scene(document,**options)
            else:
                from robot_contracts import model_for_profile
                model=model_for_profile(robot)
                candidate=Simulation(environment=document,**options,**({'robot_model':model} if model is not None else {}))
            self._phase('preparing')
            preparation=candidate.prepare()
            actual_profile=getattr(getattr(candidate,'scene_description',None),'observation_profile',None)
            if profile is not None and actual_profile!=profile:raise ValueError('Replacement scene did not load its requested observation profile')
            frozen=None
            if getattr(r,'workspace',None) not in ('rl','showcase') and hasattr(candidate,'digest'):
                from robot_contracts import simulation_contract,require_robot_match
                frozen=simulation_contract(candidate)
                if frozen['profile_id']!=robot:raise ValueError('Replacement scene did not load its requested robot configuration')
                if target_task is not None:require_robot_match(r.store.task(target_task),{'robot_contract':frozen},verify_model=True)
            task=target_task or self.task(document,actual_profile,frozen)
            # Commit only a fully ready simulation. Clearing the preview epoch
            # prevents late frames from the old environment appearing in it.
            old=r.sim;r.invalidate_preview();r.sim=candidate;candidate=None
            r.task_id=task;r.running=False;r.collection=False;r.overview_owner=None
            r.native_result=None;r.error=None
            self.operation.update(phase='completed',finished=time.time(),environment_contract=dict(r.sim.environment_contract),preparation=preparation)
            try:old.close()
            except Exception as error:self.operation['cleanup_error']=str(error)
            try:atomic_json(self.preference,dict(id=document['id'],robot_profile_id=robot))
            except OSError as error:self.operation['preference_error']=str(error)
        except Exception as error:
            if candidate is not None:
                try:candidate.close()
                except Exception as cleanup:self.operation['cleanup_error']=str(cleanup)
            self.operation.update(phase='failed',finished=time.time(),error=str(error))
            r.error='Scene load failed: '+str(error)
        r.publish()
        return True
