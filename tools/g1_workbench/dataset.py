"""Crash-visible episodes, atomic finalization, immutable recorded task/config snapshots."""
import json
import copy
import hashlib
import io
import re
import time
import uuid
from pathlib import Path
import numpy as np
from PIL import Image
from simulation import CAMERAS, ACTION_NAMES
from scene_profiles import observation_contract, normalize_observation_contract
from physics_contract import physics_contract as current_physics_contract, normalize_physics_contract
from environment_catalog import load_environment, environment_contract as contract_for_environment, normalize_environment_contract
from robot_contracts import resolve_robot_contract, require_robot_match, camera_shapes,camera_calibration,data_physics
from robot_profiles import UR3_HAND_E_ID


def atomic_json(path, obj):
    pending=path.with_suffix(path.suffix+'.pending')
    pending.write_text(json.dumps(obj,indent=2,ensure_ascii=False,allow_nan=False)+'\n',encoding='utf-8')
    # Windows readers/antivirus may briefly omit FILE_SHARE_DELETE. Preserve the
    # old complete file and retry replacement; never unlink it as a fallback.
    for attempt in range(20):
        try: pending.replace(path); break
        except PermissionError:
            if attempt==19: raise
            time.sleep(min(.01*(attempt+1),.1))


def json_bytes(value):
    """Canonical bytes for frozen metadata embedded in immutable data releases."""
    return (json.dumps(value,indent=2,ensure_ascii=False,allow_nan=False)+'\n').encode('utf-8')


def task_revision(task):
    """Stable task version: saving unchanged content does not create a revision."""
    content={key:value for key,value in task.items() if key not in ('updated','revision')}
    return hashlib.sha256(json.dumps(content,sort_keys=True,separators=(',',':'),ensure_ascii=False,allow_nan=False).encode('utf-8')).hexdigest()


def identifier(value):
    if not isinstance(value,str) or not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_-]{0,79}',value): raise ValueError('Invalid identifier')
    return value


def episode_files(episode):
    """The complete ordered payload; extra scratch files never enter a dataset."""
    yield 'episode.json'
    for i in range(episode['frames']):
        stem=f'{i:06d}'
        yield f'{stem}.json'
        yield f'{stem}-depth.npz'
        for camera in CAMERAS:yield f'{stem}-{camera}.png'


def hash_part(digest, name, value):
    digest.update(name.encode('utf-8')); digest.update(b'\0')
    digest.update(hashlib.sha256(value).digest())


def require_vector(value, size, field):
    array=np.asarray(value,dtype=float)
    if array.shape!=(size,) or not np.isfinite(array).all():raise ValueError(f'{field} must contain {size} finite values')
    return array


def environment_object_ids(contract):
    """Resolve the pinned geometry definition, never guess a different revision."""
    contract=normalize_environment_contract(contract)
    try:document=load_environment(contract['id'])
    except (KeyError,ValueError,OSError) as error:
        raise ValueError(f'Environment definition is unavailable for {contract["id"]}; an unverified scene cannot be recorded') from error
    if contract_for_environment(document)!=contract:
        raise ValueError('Environment definition revision differs from the recorded contract')
    objects=document.get('objects',[])
    return sorted(objects if isinstance(objects,dict) else [item['id'] for item in objects])


def validate_object_states(state, contract):
    expected=environment_object_ids(contract)
    values=state.get('world_from_objects')
    if values is None:
        if expected:raise ValueError('Frame is missing environment object states')
        values={}
    if not isinstance(values,dict) or any(not isinstance(key,str) for key in values) or sorted(values)!=expected:
        raise ValueError('Frame environment object IDs differ from the pinned scene definition')
    result={}
    for name,value in values.items():
        matrix=np.asarray(value)
        if matrix.shape!=(4,4) or matrix.dtype.kind not in 'iuf' or not np.isfinite(matrix).all():
            raise ValueError(f'{name}: environment object transform must be a finite 4x4 matrix')
        matrix=matrix.astype(float)
        rotation=matrix[:3,:3]
        if (not np.allclose(matrix[3],[0,0,0,1],atol=1e-7,rtol=0)
                or not np.allclose(rotation.T@rotation,np.eye(3),atol=1e-5,rtol=0)
                or not np.isclose(np.linalg.det(rotation),1,atol=1e-5,rtol=0)):
            raise ValueError(f'{name}: environment object transform is not rigid')
        result[name]=matrix.tolist()
    return result


def validate_state(state, model_sha256, previous=None, robot_contract=None):
    normalize_observation_contract(state.get('observation_profile'))
    data_physics(state)
    validate_object_states(state,normalize_environment_contract(state.get('environment_contract')))
    if state.get('model_sha256')!=model_sha256:raise ValueError('Frame model/calibration revision differs from episode')
    # The episode boundary verifies prepared asset bytes once. Per-frame checks
    # compare with that frozen identity rather than rereading every STL at 10 Hz.
    frozen=resolve_robot_contract(state,verify_model=robot_contract is None)
    if robot_contract is not None:require_robot_match(state,{'robot_contract':robot_contract})
    if state.get('action_names')!=frozen['action_names']:raise ValueError('Frame action order does not match its robot contract')
    if frozen['profile_id']==UR3_HAND_E_ID:
        names=state.get('joint_names')
        physical=frozen['model_contract']['physical_state_names']
        if (not isinstance(names,list) or any(not isinstance(n,str) for n in names)
                or len(names)!=16 or len(set(names))!=16 or set(names)!=set(physical)):
            raise ValueError('Hand-E frame requires all sixteen uniquely named physical coordinates')
        # Solver excursions remain measured evidence. Only shape/type/finiteness
        # is checked here; measured joint positions are never clipped to limits.
        for field,size in (('joint_positions',16),('joint_velocities',16),('commanded_positions',16),('target_positions',16),('motor_targets',16),('observation',14),('action',14)):
            values=state.get(field)
            if (not isinstance(values,(list,tuple)) or any(isinstance(v,(bool,np.bool_))
                    or not isinstance(v,(int,float,np.integer,np.floating)) for v in values)):
                raise ValueError('Hand-E '+field+' requires numeric SI coordinates')
            require_vector(values,size,'Hand-E '+field)
    if frozen.get('sensor_sampling_contract') is not None and state.get('sensor_sampling_contract')!=frozen['sensor_sampling_contract']:
        raise ValueError('Frame native camera sampling/calibration differs from its robot contract')
    if frozen.get('sensor_sampling_contract') is not None and state.get('camera_calibration')!=camera_calibration(state):
        raise ValueError('Frame camera intrinsics/extrinsics differ from the frozen robot assembly')
    t=state.get('sim_time')
    if isinstance(t,bool) or not isinstance(t,(int,float)) or not np.isfinite(t) or t<0:raise ValueError('Invalid simulation timestamp')
    if previous is not None and abs(t-previous-.1)>.00001:raise ValueError('Non-uniform simulation timestamps')
    for field in ('observation','action'):require_vector(state[field],len(frozen['action_names']),field)
    for side in ('left','right'):
        pose=state['end_effectors'][side]
        require_vector(pose['position'],3,f'{side} position')
        quaternion=require_vector(pose['quaternion_xyzw'],4,f'{side} quaternion')
        if abs(np.linalg.norm(quaternion)-1)>.001:raise ValueError('Non-unit end-effector quaternion')
    calibration=state.get('camera_calibration',{})
    for camera in CAMERAS:
        if camera in calibration:
            k=np.asarray(calibration[camera]['intrinsics'],dtype=float)
            if k.shape!=(3,3) or not np.isfinite(k).all() or k[0,0]<=0 or k[1,1]<=0:raise ValueError(f'{camera}: invalid intrinsics')
        if 'world_from_optical' in state:
            matrix=np.asarray(state['world_from_optical'][camera],dtype=float)
            if matrix.shape!=(4,4) or not np.isfinite(matrix).all() or not np.allclose(matrix[3],[0,0,0,1]):raise ValueError(f'{camera}: invalid optical transform')
            rotation=matrix[:3,:3]
            if not np.allclose(rotation.T@rotation,np.eye(3),atol=1e-5) or not np.isclose(np.linalg.det(rotation),1,atol=1e-5):raise ValueError(f'{camera}: optical rotation is not rigid')
    return float(t)


class Store:
    def __init__(self, root):
        self.root=Path(root); self.root.mkdir(parents=True,exist_ok=True)
        (self.root/'tasks').mkdir(exist_ok=True); (self.root/'episodes').mkdir(exist_ok=True)
        self.active=None

    def tasks(self):
        return [json.loads(p.read_text(encoding='utf-8')) for p in sorted((self.root/'tasks').glob('*.json'))]

    def task(self, tid):
        p=self.root/'tasks'/f'{identifier(tid)}.json'
        if not p.is_file(): raise ValueError('Task does not exist')
        return json.loads(p.read_text(encoding='utf-8'))

    def save_task(self, tid, title, instruction, *, environment_contract=None, workflow=None, observation_profile=None, robot_contract=None, physics_contract=None,operation_contract=None):
        if isinstance(observation_profile,str):observation_profile=observation_contract(observation_profile)
        identifier(tid)
        if not isinstance(title,str) or not title.strip() or len(title)>200: raise ValueError('Task title required (max 200 characters)')
        if not isinstance(instruction,str) or not instruction.strip() or len(instruction)>2000: raise ValueError('Task instruction required (max 2000 characters)')
        if self.active and self.active['task']['id']==tid: raise ValueError('Finish the current episode before editing its task')
        path=self.root/'tasks'/f'{tid}.json'
        profile=(normalize_observation_contract(self.task(tid).get('observation_profile'))
                 if path.exists() else normalize_observation_contract(observation_profile) if observation_profile is not None else observation_contract('nexus-balanced-rgbd-v2'))
        if path.exists() and workflow is not None and observation_profile is not None and profile!=normalize_observation_contract(observation_profile):
            raise ValueError('This task has a frozen observation profile; load its original profile or create a new task')
        physics=(normalize_physics_contract(self.task(tid).get('physics_contract'))
                 if path.exists() else normalize_physics_contract(physics_contract) if physics_contract is not None else current_physics_contract())
        # Editing words cannot relabel a task's recorded environment. A new
        # environment requires a new task ID, even when the caller's active
        # workspace differs from the task currently being edited.
        environment=(normalize_environment_contract(self.task(tid).get('environment_contract'))
                     if path.exists() else normalize_environment_contract(environment_contract))
        if path.exists() and workflow is not None and environment_contract is not None and environment!=normalize_environment_contract(environment_contract):
            raise ValueError('This task has a frozen environment; create a new task for the selected scene')
        # Service-owned fields (archive and future metadata) survive a
        # legacy title/instruction edit. Existing episode snapshots are untouched.
        task=self.task(tid) if path.exists() else {}
        if robot_contract is None and not path.exists():robot_contract=resolve_robot_contract({})
        if robot_contract is not None:
            candidate={'robot_contract':robot_contract}
            resolve_robot_contract(candidate,verify_model=True)
            if path.exists():require_robot_match(task,candidate)
            else:task.update(robot_profile_id=robot_contract['profile_id'],robot_contract=copy.deepcopy(robot_contract))
        task.update(id=tid,title=title.strip(),instruction=instruction.strip(),updated=time.time(),observation_profile=profile,physics_contract=physics,environment_contract=environment)
        data_physics(task)
        if workflow is not None:
            from task_workflows import normalize_workflow
            task['workflow']=normalize_workflow(workflow,instruction=task['instruction'])
        if operation_contract is not None:
            from robot_contracts import validate_hand_e_operation
            checked=validate_hand_e_operation(operation_contract,resolve_robot_contract(task))
            if checked['environment_contract']!=environment or checked['physics_contract']!=physics:
                raise ValueError('Task operation differs from its frozen environment/physics')
            from scene_profiles import is_rgbd_sensor_profile
            if not is_rgbd_sensor_profile(profile):
                raise ValueError('Hand-E task operation requires a registered calibrated RGB-D profile')
            if path.exists() and task.get('operation_contract')!=checked:
                raise ValueError('This task has a frozen operation; create a new task ID')
            task['operation_contract']=checked
        task['revision']=task_revision(task)
        atomic_json(self.root/'tasks'/f'{tid}.json',task); return task

    def episodes(self, tid=None):
        values=[json.loads(p.read_text(encoding='utf-8')) for p in sorted((self.root/'episodes').glob('*/episode.json'))]
        return [v for v in values if tid is None or v['task']['id']==tid]

    def begin(self, task_id, source, model_sha256, *, observation_profile=None, physics_contract=None, environment_contract=None,
              collection_context=None, robot_contract=None, sensor_sampling_contract=None):
        if self.active: raise ValueError('Episode already recording')
        tid=identifier(task_id); task=self.task(tid)
        live={'model_sha256':model_sha256}
        if robot_contract is not None:live['robot_contract']=robot_contract
        frozen=require_robot_match(task,live,verify_model=True)
        data_physics(task)
        if frozen['profile_id']==UR3_HAND_E_ID:
            data_physics(dict(live,physics_contract=physics_contract))
        if frozen.get('sensor_sampling_contract')!=sensor_sampling_contract:
            raise ValueError('Current native sensor sampling differs from the frozen robot contract')
        profile=normalize_observation_contract(task.get('observation_profile'))
        physics=normalize_physics_contract(task.get('physics_contract'))
        environment=normalize_environment_contract(task.get('environment_contract'))
        if normalize_environment_contract(environment_contract)!=environment:
            raise ValueError('Current environment differs from this task; select its pinned scene or create a new task ID')
        if physics_contract is not None and normalize_physics_contract(physics_contract)!=physics:
            raise ValueError('Current physics engine/controller differs from this task; create a new Nexus task instead of relabeling legacy data')
        if observation_profile is not None and normalize_observation_contract(observation_profile)!=profile:
            raise ValueError('Current camera observation profile differs from this task; select its matching profile or create a new task')
        if any(e['status']=='saved' and e['model_sha256']!=model_sha256 for e in self.episodes(tid)):
            raise ValueError('This task contains a different model/calibration revision; create a new task ID')
        if any(e['status']=='saved' and normalize_observation_contract(e.get('observation_profile'))!=profile for e in self.episodes(tid)):
            raise ValueError('This task contains a different camera observation profile; create a new task ID')
        if any(e['status']=='saved' and normalize_physics_contract(e.get('physics_contract'))!=physics for e in self.episodes(tid)):
            raise ValueError('This task contains a different physics engine/controller; create a new task ID')
        if any(e['status']=='saved' and normalize_environment_contract(e.get('environment_contract'))!=environment for e in self.episodes(tid)):
            raise ValueError('This task contains a different environment contract; create a new task ID')
        context=None
        if collection_context is not None:
            if not isinstance(collection_context,dict):raise ValueError('collection_context must be a JSON object')
            try:raw=json_bytes(collection_context)
            except (TypeError,ValueError,OverflowError) as error:raise ValueError('collection_context must contain finite JSON data') from error
            if len(raw)>65536:raise ValueError('collection_context exceeds 64 KiB')
            context=json.loads(raw)
            for field in ('source_demo_id','source_group'):
                if field in context and context[field] is not None:identifier(context[field])
            for field in ('seed','index'):
                if field in context and (type(context[field]) is not int or not 0<=context[field]<2**32):
                    raise ValueError(f'collection_context.{field} must be a uint32 integer')
        object_ids=environment_object_ids(environment)
        from environment_catalog import retain_environment_definition
        retain_environment_definition(load_environment(environment['id']),self.root)
        eid=time.strftime('%Y%m%d-%H%M%S')+'-'+uuid.uuid4().hex[:8]
        directory=self.root/'episodes'/eid; directory.mkdir()
        self.active=dict(schema='dorobot.g1-episode.v1',id=eid,task=task,status='recording',source=source,
                         model_sha256=model_sha256,robot_profile_id=frozen['profile_id'],robot_contract=frozen,
                         observation_profile=profile,physics_contract=physics,environment_contract=environment,environment_object_ids=object_ids,created=time.time(),frames=0,fps=10,action_names=frozen['action_names'],
                         depth_units='meters',depth_invalid=0,pose_quaternion='xyzw',pose_frame='world',
                         target_type='non-colliding reach marker',base_mode='fixed',joint_units='radians; grippers meters')
        if context is not None:self.active['collection_context']=context
        if sensor_sampling_contract is not None:self.active['sensor_sampling_contract']=copy.deepcopy(sensor_sampling_contract)
        if 'workflow' in task and task['workflow'].get('success',{}).get('kind')!='reach':
            self.active['target_type']='task-defined; no automatic reach target'
        atomic_json(directory/'episode.json',self.active); return copy.deepcopy(self.active)

    def append(self, state, images, depths):
        if not self.active: raise ValueError('No recording episode')
        state=copy.deepcopy(state)
        environment=normalize_environment_contract(state.get('environment_contract'))
        if environment!=normalize_environment_contract(self.active.get('environment_contract')):
            raise ValueError('Environment changed during the episode; no frame was written')
        timestamp=validate_state(state,self.active['model_sha256'],self.active.get('last_sim_time'),self.active.get('robot_contract'))
        if normalize_observation_contract(state.get('observation_profile'))!=normalize_observation_contract(self.active.get('observation_profile')):
            raise ValueError('Camera observation profile changed during the episode; no frame was written')
        if normalize_physics_contract(state.get('physics_contract'))!=normalize_physics_contract(self.active.get('physics_contract')):
            raise ValueError('Physics engine/controller changed during the episode; no frame was written')
        objects=validate_object_states(state,environment)
        if set(images)!=set(CAMERAS) or set(depths)!=set(CAMERAS):raise ValueError('A sample requires all three RGB-D cameras')
        shapes=camera_shapes(self.active)
        for camera in CAMERAS:
            rgb,depth=np.asarray(images[camera]),np.asarray(depths[camera])
            if rgb.shape!=(*shapes[camera],3) or rgb.dtype!=np.uint8:raise ValueError(f'{camera}: invalid RGB sample')
            if depth.shape!=shapes[camera] or depth.dtype!=np.float32 or not np.isfinite(depth).all() or (depth<0).any():raise ValueError(f'{camera}: invalid depth sample')
        renderer=state.get('renderer')
        if self.active['frames']==0:self.active['renderer']=renderer
        elif self.active.get('renderer')!=renderer:raise ValueError('Renderer changed during an episode; finish it before switching')
        directory=self.root/'episodes'/self.active['id']; i=self.active['frames']; stem=f'{i:06d}'
        for name in CAMERAS:
            Image.fromarray(images[name]).save(directory/f'{stem}-{name}.png')
        np.savez_compressed(directory/f'{stem}-depth.npz',**depths)
        # Keep the caller's state immutable. New recordings explicitly freeze
        # even legacy-flat defaults; validation never rewrites old files.
        recorded=copy.deepcopy(state)
        recorded['environment_contract']=copy.deepcopy(environment)
        recorded['world_from_objects']=objects
        atomic_json(directory/f'{stem}.json',recorded)
        self.active['frames']+=1
        self.active['last_sim_time']=timestamp
        # Persist on every frame: recovery never advertises unflushed samples.
        atomic_json(directory/'episode.json',self.active)

    def finish(self, keep=True, success=None, *, terminal_assessment=None):
        if not self.active: raise ValueError('No recording episode')
        if keep and self.active['frames']<2: raise ValueError('Need at least two frames; discard empty episodes')
        if terminal_assessment is not None:
            self.active['terminal_assessment']=json.loads(json.dumps(terminal_assessment,allow_nan=False))
        self.active.update(status='saved' if keep else 'discarded',success=success,finished=time.time())
        atomic_json(self.root/'episodes'/self.active['id']/'episode.json',self.active)
        # Producer reads its final version only after atomic_json has closed and
        # published the original bytes. The hash is a return receipt, never a
        # new field in the raw episode header.
        result=self.active.copy();self.active=None
        final_bytes=(self.root/'episodes'/result['id']/'episode.json').read_bytes()
        result['header_sha256']=hashlib.sha256(final_bytes).hexdigest()
        return result

    def update_episode(self, eid, status):
        if status not in ('saved','discarded'): raise ValueError('Review status must be saved or discarded')
        eid=identifier(eid)
        if self.active and self.active['id']==eid: raise ValueError('Finish active episode first')
        path=self.root/'episodes'/eid/'episode.json'; value=json.loads(path.read_text(encoding='utf-8'))
        interrupted=value['status']=='recording' or value.get('interrupted',False)
        if status=='saved' and (interrupted or value.get('frames',0)<2 or 'finished' not in value):
            raise ValueError('Incomplete/interrupted episode cannot be promoted; record it again')
        if interrupted:value['interrupted']=True
        value['status']=status; atomic_json(path,value); return value

    def validate(self, task_id, *, progress=None, cancelled=None, episode_ids=None, task_snapshot=None,
                 episode_snapshots=None, include_files=False, measurement_frame_ranges=None,prepared_model=None):
        task=self.task(task_id) if task_snapshot is None else task_snapshot
        if prepared_model is not None:resolve_robot_contract(task,verify_model=True,prepared_model=prepared_model)
        if (not isinstance(task,dict) or task.get('id')!=task_id
                or not isinstance(task.get('instruction'),str) or not task['instruction'].strip()):
            raise ValueError('Invalid frozen task instruction')
        identifier(task_id)
        if episode_snapshots is not None:
            if not isinstance(episode_snapshots,dict) or any(not isinstance(value,dict) or identifier(key)!=value.get('id') for key,value in episode_snapshots.items()):
                raise ValueError('Invalid frozen episode snapshots')
            available=copy.deepcopy(list(episode_snapshots.values()))
        else:available=self.episodes(task_id)
        rejected=[]
        task_profile=normalize_observation_contract(task.get('observation_profile'))
        task_physics=data_physics(task)
        task_environment=normalize_environment_contract(task.get('environment_contract'))
        if episode_ids is None:episodes=[e for e in available if e['status']=='saved']
        else:
            selected=[identifier(value) for value in episode_ids]
            if len(selected)!=len(set(selected)):raise ValueError('Duplicate episode IDs in the frozen dataset')
            mapping={e['id']:e for e in available}
            rejected=[eid for eid in selected if eid not in mapping or mapping[eid]['status']!='saved']
            episodes=[mapping[eid] for eid in sorted(selected) if eid not in rejected]
        errors=[]; error_count=0; warnings=set(); samples=0; digests=set(); hashes={}; files={}; processed=0
        from measurement_provenance import MeasurementInventory
        measurement = MeasurementInventory()
        total=sum(max(0,e.get('frames',0)) for e in episodes if isinstance(e.get('frames'),int))
        def problem(message):
            nonlocal error_count
            error_count+=1
            if len(errors)<100:errors.append(message)
        for eid in rejected:problem(f'Selected episode is missing or no longer saved: {eid}')
        if progress:progress(0,total)
        for episode in episodes:
            if cancelled and cancelled():raise InterruptedError('Dataset validation cancelled')
            directory=self.root/'episodes'/identifier(episode['id']); previous=None; last_frame=None;digest=hashlib.sha256(); payload={}
            def add_hash(name,raw):
                hash_part(digest,name,raw)
                if include_files:payload[name]=dict(bytes=len(raw),sha256=hashlib.sha256(raw).hexdigest())
            try:
                frozen=require_robot_match(task,episode,verify_model=True,prepared_model=prepared_model)
                if episode.get('schema')!='dorobot.g1-episode.v1' or episode.get('action_names')!=frozen['action_names']:raise ValueError('Episode schema/action contract mismatch')
                require_robot_match(episode['task'],episode)
                shapes=camera_shapes(episode)
                if episode.get('task',{}).get('id')!=task_id:raise ValueError('Episode task mismatch')
                instruction=episode['task'].get('instruction')
                if not isinstance(instruction,str) or not instruction.strip():raise ValueError('Episode language instruction is empty')
                if instruction!=task['instruction']:
                    raise ValueError('Episode instruction differs from the frozen task; create a new task for changed instructions or restore the original instruction. Existing episodes are preserved')
                if 'workflow' in episode['task'] or 'workflow' in task:
                    from task_workflows import task_semantics
                    if task_semantics(episode['task'])!=task_semantics(task):
                        raise ValueError('Episode goal/success conditions differ from the frozen task; create a new task instead of relabelling recordings')
                episode_profile=normalize_observation_contract(episode.get('observation_profile'))
                if episode_profile!=task_profile:
                    raise ValueError('Episode camera observation profile differs from the frozen task; legacy and balanced recordings cannot be mixed. Create a new task; existing data is preserved')
                episode_physics=normalize_physics_contract(episode.get('physics_contract'))
                if episode_physics!=task_physics:raise ValueError('Episode physics engine/controller differs from the frozen task; cross-simulator datasets cannot be mixed')
                episode_environment=normalize_environment_contract(episode.get('environment_contract'))
                if episode_environment!=task_environment:
                    raise ValueError('Episode environment differs from the frozen task; room and flat recordings cannot be mixed')
                if normalize_environment_contract(episode['task'].get('environment_contract'))!=episode_environment:
                    raise ValueError('Episode environment differs from its frozen task snapshot')
                object_ids=environment_object_ids(episode_environment)
                if episode.get('environment_object_ids',[])!=object_ids:
                    raise ValueError('Episode environment object IDs differ from the pinned scene definition')
                if not isinstance(episode.get('frames'),int) or episode['frames']<2:raise ValueError('Saved episode requires at least two frames')
                if episode.get('interrupted') or 'finished' not in episode:raise ValueError('Saved episode has no complete finalization')
                if episode.get('fps')!=10 or episode.get('depth_units')!='meters' or episode.get('depth_invalid')!=0:raise ValueError('Episode timing/depth contract mismatch')
                if not re.fullmatch('[0-9a-f]{64}',episode.get('model_sha256','')):raise ValueError('Invalid model revision hash')
                digests.add(episode['model_sha256'])
                add_hash('episode.json',json_bytes(episode) if episode_snapshots is not None else (directory/'episode.json').read_bytes())
            except (ValueError,KeyError,TypeError,OSError) as error:
                problem(f'{episode.get("id")}: {error}');continue
            for i in range(episode['frames']):
                if cancelled and cancelled():raise InterruptedError('Dataset validation cancelled')
                try:
                    stem=f'{i:06d}'; raw=(directory/f'{stem}.json').read_bytes(); add_hash(f'{stem}.json',raw)
                    s=json.loads(raw)
                    bounds=(measurement_frame_ranges or {}).get(episode['id'],[0,episode['frames']])
                    if (not isinstance(bounds,(list,tuple)) or len(bounds)!=2
                            or any(type(n) is not int for n in bounds) or not 0<=bounds[0]<bounds[1]<=episode['frames']):
                        raise ValueError('Invalid measurement provenance frame range')
                    measurement.add(s,episode['id'],selected=bounds[0]<=i<bounds[1])
                    if normalize_environment_contract(s.get('environment_contract'))!=episode_environment:
                        raise ValueError('Environment changed inside episode')
                    previous=validate_state(s,episode['model_sha256'],previous,frozen)
                    from data_quality import validate_grasp_geometry
                    validate_grasp_geometry(s,task)
                    if normalize_observation_contract(s.get('observation_profile'))!=episode_profile:raise ValueError('Camera observation profile changed inside episode')
                    if normalize_physics_contract(s.get('physics_contract'))!=episode_physics:raise ValueError('Physics engine/controller changed inside episode')
                    if s.get('renderer')!=episode.get('renderer'):raise ValueError('Renderer provenance changed inside episode')
                    if 'world_from_optical' not in s:warnings.add('Legacy frames have no world_from_optical transforms')
                    raw=(directory/f'{stem}-depth.npz').read_bytes(); add_hash(f'{stem}-depth.npz',raw)
                    with np.load(io.BytesIO(raw),allow_pickle=False) as depths:
                        if set(depths.files)!=set(CAMERAS):raise ValueError('Depth archive must contain exactly the three cameras')
                        for name in CAMERAS:
                            raw=(directory/f'{stem}-{name}.png').read_bytes();add_hash(f'{stem}-{name}.png',raw)
                            with Image.open(io.BytesIO(raw)) as image:
                                if image.size!=shapes[name][::-1] or image.mode!='RGB':raise ValueError(f'{name}: invalid RGB size/mode')
                                image.load() # Decode all pixels; a valid PNG header alone is insufficient.
                            depth=depths[name]
                            if depth.shape!=shapes[name] or depth.dtype!=np.float32 or not np.isfinite(depth).all() or (depth<0).any():raise ValueError(f'{name}: invalid metric depth')
                            if name in s.get('camera_calibration',{}):
                                camera=s['camera_calibration'][name];valid=depth[depth>0]
                                if valid.size and ((valid<float(camera['near'])-1e-5).any() or (valid>float(camera['far'])+1e-5).any()):raise ValueError(f'{name}: depth outside declared sensor range')
                    last_frame=s;samples+=1
                except Exception as error:problem(f'{episode["id"]}/{i}: {error}')
                processed+=1
                if progress and (processed%25==0 or processed==total):progress(processed,total)
            try:
                from data_quality import validate_grasp_terminal
                validate_grasp_terminal(episode,task,last_frame)
            except (ValueError,KeyError,TypeError) as error:problem(f'{episode["id"]}/terminal: {error}')
            hashes[episode['id']]=digest.hexdigest()
            if include_files:files[episode['id']]=payload
        if not episodes:problem('No saved episodes')
        if len(digests)>1:problem('Mixed model/calibration revisions; create separate datasets')
        try:measurement.require_homogeneous()
        except ValueError as error:problem(str(error))
        # Split by episode, never by adjacent frames. A single episode is smoke-only.
        ids=[e['id'] for e in episodes]; ids.sort(key=lambda x:hashlib.sha256(x.encode()).hexdigest())
        n=max(1,round(len(ids)*.2)) if len(ids)>1 else 0
        content=hashlib.sha256(json.dumps(hashes,sort_keys=True).encode()).hexdigest()
        report=dict(schema='dorobot.g1-validation.v1',task_id=task_id,task_instruction=task['instruction'],valid=not errors,errors=errors,error_count=error_count,warnings=sorted(warnings),
                    episodes=len(ids),samples=samples,training=ids[n:],validation=ids[:n],
                    smoke_only=len(ids)<10,model_sha256=next(iter(digests),None),observation_profile=task_profile,physics_contract=task_physics,
                    environment_contract=task_environment,environment_object_ids=environment_object_ids(task_environment),
                    episode_sha256=hashes,dataset_sha256=content,measurement_provenance=measurement.report())
        if include_files:report['file_manifest']=files
        frozen=resolve_robot_contract(task)
        report.update(robot_profile_id=frozen['profile_id'],robot_contract=frozen,action_names=frozen['action_names'])
        return report
