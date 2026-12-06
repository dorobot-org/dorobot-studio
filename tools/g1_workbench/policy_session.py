"""Bounded asynchronous policy transport; the physics owner never writes a pipe.

Pausing advances a generation and resets the worker's action chunk. Late answers
from an older generation are discarded rather than applied after resuming.
"""
import json
import multiprocessing as mp
from pathlib import Path
import queue
import threading
import time
import traceback
import numpy as np
from physics_contract import physics_contract, require_physics_contract
from scene_profiles import observation_contract, normalize_observation_contract,SENSOR_PROFILES
from environment_catalog import normalize_environment_contract
from measurement_provenance import FIELD as MEASUREMENT_FIELD, provenance_from
from robot_contracts import resolve_robot_contract,require_robot_match,is_hand_e,data_physics,require_hand_e_scene,camera_shapes,validate_hand_e_operation


def validate_contract(path, digest, expected_task=None,*,expected_scene=None):
    """Validate identity before loading weights or allocating an accelerator."""
    path=Path(path)
    if path.is_dir():
        from simulation import ACTION_NAMES, CAMERAS
        from vla import CONTRACT
        manifest=json.loads((path/'g1-contract.json').read_text(encoding='utf-8'))
        hand_e=is_hand_e(manifest)
        robot=resolve_robot_contract(manifest,verify_model=not hand_e)
        manifest[MEASUREMENT_FIELD]=provenance_from(manifest)
        if manifest.get('action_label_source','slewed_command') not in ('slewed_command','requested_target'):
            raise ValueError('Unsupported checkpoint action label semantics')
        if hand_e:data_physics(manifest)
        else:require_physics_contract(manifest.get('physics_contract'),physics_contract())
        profile=normalize_observation_contract(manifest.get('observation_profile'))
        if profile['id'] not in SENSOR_PROFILES:
            raise ValueError('VLA checkpoint camera observation profile differs from the Nexus renderer')
        from scene_profiles import is_rgbd_sensor_profile
        if hand_e and not is_rgbd_sensor_profile(profile):raise ValueError('Hand-E checkpoint requires registered RGB-D v2/v3')
        if (manifest.get('schema')!=CONTRACT or manifest.get('model_sha256')!=digest
                or manifest.get('action_names')!=robot['action_names']
                or manifest.get('cameras')!=list(CAMERAS) or manifest.get('fps')!=10):
            raise ValueError('VLA checkpoint scene/action/camera/timing contract mismatch')
        task=manifest.get('task',{})
        require_robot_match(task,manifest,verify_model=not hand_e)
        if hand_e:
            data_physics(task)
            for metadata in (manifest,task):
                if 'operation_contract' in metadata:validate_hand_e_operation(metadata['operation_contract'],robot)
            from hand_e_adapters import validate_policy_task
            validate_policy_task(task)
            if manifest.get('operation_contract') is not None and task.get('operation_contract') is not None and manifest['operation_contract']!=task['operation_contract']:
                raise ValueError('Hand-E task/model operation contracts differ')
            if expected_scene is not None:
                require_hand_e_scene(manifest,expected_scene)
                require_hand_e_scene(task,expected_scene)
        environment=normalize_environment_contract(manifest.get('environment_contract'))
        if normalize_environment_contract(task.get('environment_contract'))!=environment:
            raise ValueError('VLA checkpoint task environment differs from its model contract')
        require_physics_contract(task.get('physics_contract'),manifest['physics_contract'])
        if normalize_observation_contract(task.get('observation_profile'))!=profile:
            raise ValueError('VLA checkpoint task observation profile differs from its input contract')
        from task_workflows import resolve_workflow,task_semantics
        if 'workflow' in task:resolve_workflow(task)
        if expected_task is not None and any(task.get(key)!=expected_task.get(key) for key in ('id','instruction')):
            raise ValueError('Checkpoint belongs to a different task or instruction revision; select its saved task')
        if expected_task is not None:
            require_robot_match(expected_task,manifest,verify_model=not hand_e)
            if hand_e and expected_scene is not None:require_hand_e_scene(expected_task,expected_scene)
            if normalize_environment_contract(expected_task.get('environment_contract'))!=environment:
                raise ValueError('Selected task environment differs from checkpoint; switch scenes or select its saved task')
            require_physics_contract(expected_task.get('physics_contract'),manifest['physics_contract'])
            if normalize_observation_contract(expected_task.get('observation_profile'))!=profile:
                raise ValueError('Selected task camera observation profile differs from checkpoint')
            if ('workflow' in task or 'workflow' in expected_task) and task_semantics(task)!=task_semantics(expected_task):
                raise ValueError('Selected task posture/goal/success conditions differ from checkpoint; select its frozen task')
        return 'vla',manifest
    from rl import CONTRACT
    manifest=json.loads(path.with_suffix('.json').read_text(encoding='utf-8'))
    require_physics_contract(manifest.get('physics_contract'),physics_contract())
    if (manifest.get('contract')!=CONTRACT or manifest.get('model_sha256')!=digest
            or manifest.get('observation_dim')!=23 or manifest.get('action_dim')!=7):
        raise ValueError('PPO checkpoint scene/action/observation contract mismatch')
    if expected_task is not None:
        if normalize_environment_contract(expected_task.get('environment_contract'))!=normalize_environment_contract(manifest.get('environment_contract')):
            raise ValueError('Selected task environment differs from checkpoint')
        from task_packages import _task_side
        if _task_side(expected_task)!='left':raise ValueError('This PPO controller is a left-arm reach policy; select a left-arm task')
        require_physics_contract(expected_task.get('physics_contract'),manifest['physics_contract'])
    return 'rl',manifest


def validate_live_input(value,manifest,kind,*,expected_scene=None):
    if kind=='vla' and manifest.get('action_label_source','slewed_command') not in ('slewed_command','requested_target'):
        raise ValueError('Unsupported checkpoint action label semantics')
    require_physics_contract(value.get('physics_contract'),manifest.get('physics_contract'))
    if normalize_environment_contract(value.get('environment_contract'))!=normalize_environment_contract(manifest.get('environment_contract')):
        raise ValueError('Live environment differs from loaded checkpoint; no prediction was made')
    if kind=='vla':
        # validate_contract checked asset bytes at load; live samples must equal
        # that complete frozen metadata without scanning meshes per prediction.
        robot=require_robot_match(value,manifest)
        if robot.get('sensor_sampling_contract')!=value.get('sensor_sampling_contract'):
            raise ValueError('Live native camera sampling differs from loaded checkpoint; no prediction was made')
        if normalize_observation_contract(value.get('observation_profile'))!=normalize_observation_contract(manifest.get('observation_profile')):
            raise ValueError('Live camera observation profile differs from loaded checkpoint; no prediction was made')
        if is_hand_e(manifest):
            if expected_scene is None:raise ValueError('Hand-E inference requires an explicitly selected scene')
            require_hand_e_scene(manifest,expected_scene)
            require_hand_e_scene(manifest,value)
            if value['operation_contract']!=expected_scene['operation_contract']:raise ValueError('Live Hand-E operation changed after loading')
            if type(value.get('sequence')) is not int or value['sequence']<0 or type(value.get('sim_time')) not in (int,float) or not np.isfinite(value['sim_time']):
                raise ValueError('Hand-E inference requires a finite native tick')
            if value.get('camera_names')!=list(robot['camera_channels']):raise ValueError('Hand-E inference camera order differs')
            state=np.asarray(value.get('state'),dtype=object)
            if (state.shape!=(14,) or any(isinstance(v,(bool,np.bool_)) or not isinstance(v,(int,float,np.integer,np.floating)) for v in state)
                    or not np.isfinite(np.asarray(state,dtype=float)).all()):raise ValueError('Invalid Hand-E fourteen-value measured state')
            shapes=camera_shapes(manifest);images=value.get('images')
            if not isinstance(images,(list,tuple)) or len(images)!=3:raise ValueError('Hand-E requires all three RGB images')
            for name,image in zip(robot['camera_channels'],images,strict=True):
                rgb=np.asarray(image)
                pose=np.asarray((value.get('world_from_optical') or {}).get(name),dtype=float)
                if rgb.shape!=(*shapes[name],3) or rgb.dtype!=np.uint8:raise ValueError('Invalid Hand-E camera image: '+name)
                if (pose.shape!=(4,4) or not np.isfinite(pose).all() or not np.allclose(pose[3],[0,0,0,1])
                        or not np.allclose(pose[:3,:3].T@pose[:3,:3],np.eye(3),atol=1e-5,rtol=0)
                        or not np.isclose(np.linalg.det(pose[:3,:3]),1.,atol=1e-5,rtol=0)):raise ValueError('Invalid Hand-E optical pose: '+name)
            if manifest.get('task') and value.get('instruction')!=manifest['task']['instruction']:raise ValueError('Hand-E live instruction differs from the loaded task')
            for side in ('left','right'):
                ee=(value.get('end_effectors') or {}).get(side) or {}
                position=np.asarray(ee.get('position'),dtype=float);rotation=np.asarray(ee.get('quaternion_xyzw'),dtype=float)
                if (position.shape!=(3,) or rotation.shape!=(4,) or not np.isfinite(position).all()
                        or not np.isfinite(rotation).all() or abs(np.linalg.norm(rotation)-1)>.001):raise ValueError('Invalid Hand-E measured end effector: '+side)


def worker(pipe, checkpoint, digest, device, expected_task=None,expected_scene=None,_adapter_launch_claims=None,n_action_steps=None):
    try:
        pipe.send({'kind':'progress','phase':'validating checkpoint'})
        path=Path(checkpoint); kind,manifest=validate_contract(path,digest,expected_task,expected_scene=expected_scene)
        if _adapter_launch_claims is not None and (kind!='vla' or not is_hand_e(manifest)):
            raise ValueError('Hand-E qualification cannot authorize another robot')
        if kind=='vla':
            if is_hand_e(manifest) and expected_scene is None:raise ValueError('Hand-E policy load requires an explicitly selected scene')
            if _adapter_launch_claims is not None:
                from hand_e_adapters import verify_policy_launch_claims
                verify_policy_launch_claims(_adapter_launch_claims,checkpoint,expected_task,expected_scene,device)
            else:
                from robot_profiles import require_policy_profile
                require_policy_profile(resolve_robot_contract(manifest)['profile_id'])
        import torch
        torch.set_num_threads(2)
        pipe.send({'kind':'progress','phase':'loading model'})
        if kind=='vla':
            from vla import setup_policy,validate_statistics
            from lerobot.policies.smolvla.processor_smolvla import make_smolvla_pre_post_processors
            stats=json.loads((path/'dataset-stats.json').read_text(encoding='utf-8'))
            validate_statistics(stats,len(resolve_robot_contract(manifest)['action_names']))
            stats={key:{name:torch.tensor(value,dtype=torch.float32) for name,value in fields.items()} for key,fields in stats.items()}
            policy=setup_policy(device,path,n_action_steps=n_action_steps)
            if hasattr(policy,'model') and hasattr(policy.model,'sample_noise'):
                policy.model.sample_noise=lambda shape,dev:torch.zeros(shape,dtype=torch.float32,device=dev)
            pre,post=make_smolvla_pre_post_processors(policy.config,stats)
            policy.reset(); execution=dict(policy.g1_execution,provider='smolvla',chunk_size=int(policy.config.chunk_size),n_action_steps=int(policy.config.n_action_steps))
        else:
            from stable_baselines3 import PPO
            policy=PPO.load(path,device='cpu'); execution={'device':'cpu','precision':'float32'}
        pipe.send({'kind':'ready','policy_kind':kind,'execution':execution,'task':manifest.get('task'),
            'action_dimension':len(resolve_robot_contract(manifest)['action_names']) if kind=='vla' else 7})
        while True:
            message=pipe.recv()
            if message is None: break
            if message['kind']=='reset':
                if kind=='vla':policy.reset()
                pipe.send({'kind':'reset','generation':message['generation']})
                continue
            value=message['value']
            validate_live_input(value,manifest,kind,expected_scene=expected_scene)
            if kind=='vla':
                state=np.asarray(value.get('state'),dtype=float)
                if state.shape!=(len(resolve_robot_contract(manifest)['action_names']),) or not np.isfinite(state).all():
                    raise ValueError('Live state differs from the frozen robot dimension')
                if expected_task is not None and value['instruction']!=expected_task['instruction']:
                    raise ValueError('Live instruction differs from the loaded task revision')
                if len(value['images'])!=3:raise ValueError('VLA requires exactly three camera images')
                batch={'task':value['instruction'],'observation.state':torch.tensor(value['state'],dtype=torch.float32)}
                for index,image in enumerate(value['images']):
                    batch[f'observation.images.camera{index+1}']=torch.from_numpy(image).permute(2,0,1).float()/255.
                with torch.inference_mode():
                    action=post(policy.select_action(pre(batch))).detach().cpu().numpy().reshape(-1)
            else:
                action,_=policy.predict(np.asarray(value['observation'],dtype=np.float32),deterministic=True)
            action=np.asarray(action,dtype=np.float32).reshape(-1)
            if action.shape!=((len(resolve_robot_contract(manifest)['action_names']),) if kind=='vla' else (7,)) or not np.isfinite(action).all():
                raise ValueError('Policy returned an invalid action shape or nonfinite values')
            pipe.send({'kind':'action','action':action.tolist(),'sequence':value['sequence'],
                       'generation':message['generation']})
    except (EOFError,BrokenPipeError):pass
    except ModuleNotFoundError as error:
        traceback.print_exc()
        try:pipe.send({'kind':'error','error':f'Missing inference dependency {error.name!r}. In the Nexus project run: mise run g1:setup --training. Dependencies are not installed automatically.'})
        except (EOFError,BrokenPipeError,OSError):pass
    except Exception as error:
        traceback.print_exc()
        try:pipe.send({'kind':'error','error':str(error)})
        except (EOFError,BrokenPipeError,OSError):pass
    finally:pipe.close()


class PolicySession:
    def __init__(self,checkpoint,digest,device,expected_task=None,*,loading_timeout=300,inference_timeout=60,_worker_target=None,expected_scene=None,_adapter_qualification=None,n_action_steps=None):
        expected_scene=json.loads(json.dumps(expected_scene,allow_nan=False)) if expected_scene is not None else None
        adapter_launch_claims=None
        if is_hand_e(expected_task or {}):
            if expected_scene is None:raise ValueError('Hand-E policy load requires an explicitly selected scene')
            validate_contract(checkpoint,digest,expected_task,expected_scene=expected_scene)
            from robot_profiles import require_policy_profile
            if _adapter_qualification is None:
                require_policy_profile(resolve_robot_contract(expected_task)['profile_id'])
            else:
                from hand_e_adapters import _Qualification
                if type(_adapter_qualification) is not _Qualification or _worker_target is not None:
                    raise ValueError('Invalid Hand-E qualification context')
                adapter_launch_claims=_adapter_qualification.policy_launch_claims(checkpoint,expected_task,expected_scene,device)
        self.status='loading'; self.phase='starting worker'; self.kind=None; self.pending=False
        self.error=None; self.actions=0; self.last_action=None; self.execution=None; self.task=expected_task
        self.expected_scene=expected_scene
        self.action_dimension=len(resolve_robot_contract(expected_task or {})['action_names'])
        self.checkpoint=str(checkpoint); self.started=time.monotonic(); self.requested_at=None
        self.loading_timeout=loading_timeout; self.inference_timeout=inference_timeout
        self._generation=0; self._pending_sequence=None; self._closed=False
        self._requests=queue.Queue(maxsize=1); self._events=queue.SimpleQueue(); self._stop=threading.Event()
        context=mp.get_context('spawn'); self.pipe,child=context.Pipe()
        args=(child,checkpoint,digest,device,expected_task)
        if expected_scene is not None or adapter_launch_claims is not None:
            args+=(expected_scene,adapter_launch_claims)
        proc_kwargs={'target': _worker_target or worker, 'args': args, 'daemon': True}
        if n_action_steps is not None:
            proc_kwargs['kwargs'] = {'n_action_steps': n_action_steps}
        self.process=context.Process(**proc_kwargs)
        try:self.process.start()
        except Exception:
            self.pipe.close(); child.close(); raise
        child.close()
        self._transport_thread=threading.Thread(target=self._transport,name='g1-policy-transport',daemon=True)
        self._transport_thread.start()

    def _transport(self):
        ready=False; sent_generation=-1
        try:
            while not self._stop.is_set():
                # A 10 ms idle receive wait was inserted before every outgoing
                # control request, even immediately after an action arrived.
                # Keep loading inexpensive, but bound ready-session latency to
                # 1 ms so IPC does not consume half a 20 ms control period.
                while self.pipe.poll(.001 if ready else .01):
                    message=self.pipe.recv(); self._events.put(message)
                    if message['kind']=='ready':ready=True
                    if message['kind']=='error':return
                if ready:
                    generation=self._generation
                    if generation!=sent_generation:
                        self.pipe.send({'kind':'reset','generation':generation}); sent_generation=generation
                    try:request=self._requests.get_nowait()
                    except queue.Empty:continue
                    if request['generation']==self._generation:
                        # Pause/resume may occur between the idle reset above and
                        # dequeue. Reset for this request before it can consume a
                        # previous generation's cached action chunk.
                        if request['generation']!=sent_generation:
                            self.pipe.send({'kind':'reset','generation':request['generation']})
                            sent_generation=request['generation']
                        self.pipe.send(request)
                elif not self.process.is_alive():
                    raise EOFError('Policy process exited during loading')
        except (EOFError,BrokenPipeError,OSError) as error:
            if not self._stop.is_set():self._events.put({'kind':'error','error':f'Policy transport closed: {error}'})
        finally:self.pipe.close()

    def _fail(self,message):
        self.status='failed'; self.phase='failed'; self.error=message; self.pending=False
        self.close()

    def poll(self):
        if self._closed:return None
        action=None
        while True:
            try:message=self._events.get_nowait()
            except queue.Empty:break
            kind=message['kind']
            if kind=='ready':
                if getattr(self,'expected_scene',None) is not None and (message.get('policy_kind')!='vla' or message.get('action_dimension')!=14):
                    self._fail('Hand-E worker returned a different action contract');return None
                self.status='ready'; self.phase='ready'; self.kind=message['policy_kind']
                self.execution=message.get('execution'); self.task=message.get('task') or self.task
                self.action_dimension=message.get('action_dimension',self.action_dimension)
            elif kind=='progress':self.phase=message['phase']
            elif kind=='error':self._fail(message['error']);return None
            elif kind=='action':
                if (message.get('generation')!=self._generation
                        or message.get('sequence')!=self._pending_sequence or not self.pending):continue
                try:action=self.decode_action(message)
                except (ValueError,KeyError,TypeError) as error:
                    self._fail('Policy returned an invalid action: '+str(error));return None
                self.pending=False; self.actions+=1; self.last_action=action
        now=time.monotonic()
        if self.status=='loading' and now-self.started>self.loading_timeout:
            self._fail('Policy loading timed out; inspect the pinned model/dependency/device setup')
        elif self.pending and now-self.requested_at>self.inference_timeout:
            self._fail('Policy inference timed out; select a smaller workload or another available device')
        elif not self.process.is_alive():self._fail(f'Policy worker exited (code {self.process.exitcode})')
        return action if self.status=='ready' else None

    def decode_action(self,message):
        if getattr(self,'expected_scene',None) is not None and (not isinstance(message.get('action'),list)
                or any(type(v) not in (int,float) for v in message['action'])):
            raise ValueError('Hand-E policy actions require numeric SI values')
        values=np.asarray(message['action'],dtype=np.float64)
        if values.shape!=((getattr(self,'action_dimension',16),) if self.kind=='vla' else (7,)) or not np.isfinite(values).all():
            raise ValueError('Shape or finite-number check failed')
        return values.tolist()

    def submit(self,value):
        if self._closed or self.status!='ready' or self.pending:return False
        if getattr(self,'expected_scene',None) is not None:
            manifest=dict(self.expected_scene,task=self.task,action_label_source='requested_target')
            validate_live_input(value,manifest,'vla',expected_scene=self.expected_scene)
        request={'kind':'predict','generation':self._generation,'value':value}
        try:self._requests.put_nowait(request)
        except queue.Full:return False
        self.pending=True; self._pending_sequence=value['sequence']; self.requested_at=time.monotonic()
        return True

    def suspend(self):
        """Drop outstanding results and reset cached action chunks before resume."""
        if self._closed:return
        self._generation+=1; self.pending=False; self._pending_sequence=None
        while True:
            try:self._requests.get_nowait()
            except queue.Empty:break

    def state(self):
        return dict(status=self.status,phase=self.phase,kind=self.kind,error=self.error,actions=self.actions,
                    checkpoint=self.checkpoint,last_action=self.last_action,execution=self.execution,
                    task=self.task,pending=self.pending,generation=self._generation,action_projection=getattr(self,'last_projection',None),
                    elapsed_seconds=round(time.monotonic()-self.started,2))

    def close(self):
        if self._closed:return
        self._closed=True; self._stop.set(); self.pending=False
        if self.status!='failed':self.status='stopped'; self.phase='stopped'
        # Killing the owned worker also unblocks the transport's possible large
        # pipe write. No image-sized serialization or blocking send happens here.
        if self.process.is_alive():self.process.terminate()
        self.process.join(timeout=.15)
        if self.process.is_alive():self.process.kill()
        def reap():
            self.process.join(timeout=5); self._transport_thread.join(timeout=1)
        threading.Thread(target=reap,name='g1-policy-reaper',daemon=True).start()
