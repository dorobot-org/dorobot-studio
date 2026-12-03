from native_ppo_profiles import PPO_RUNNERS,binding
"""Imported task lifecycle, independent of the native UI and any LLM provider."""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import time
import uuid
import numpy as np
from dataset import atomic_json
from policy_session import PolicySession
from physics_contract import physics_contract, require_physics_contract
from scene_profiles import normalize_observation_contract
from policy_actions import project_policy_action
from robot_contracts import is_hand_e,hand_e_selected_scene


def hand_e_prediction_input(sim,instruction):
    """One immutable native tick for all RGB inputs and measured metadata."""
    scene=hand_e_selected_scene(sim)
    state,images,_depths=sim.capture()
    from policy_session import validate_live_input
    value={key:state.get(key) for key in ('sequence','sim_time','physics_contract','environment_contract','observation_profile',
        'robot_contract','sensor_sampling_contract','camera_calibration','world_from_optical','end_effectors')}
    names=list(state['robot_contract']['camera_channels'])
    if set(images)!=set(names) or set(_depths)!=set(names):raise ValueError('Hand-E prediction capture requires all three RGB-D views')
    from robot_contracts import camera_shapes
    for name,shape in camera_shapes(state).items():
        depth=np.asarray(_depths[name])
        if depth.shape!=shape or depth.dtype!=np.float32 or not np.isfinite(depth).all() or (depth<0).any():
            raise ValueError('Invalid Hand-E prediction depth evidence: '+name)
    value.update(state=state['observation'],images=[images[n] for n in names],camera_names=names,
        instruction=instruction,operation_contract=scene['operation_contract'])
    validate_live_input(value,dict(scene,action_label_source='requested_target'),'vla',expected_scene=scene)
    return value


def prepare_locomotion(env,predictor,command):
    """Discard first-step kernel compilation before a live session is ready."""
    started=time.monotonic()
    observation,_=env.reset(seed=42,options={'command':command})
    initial=observation.copy()
    env.step(predictor.predict(observation))
    observation,_=env.reset(seed=42,options={'command':command})
    if not np.array_equal(initial,observation) or env.count!=0 or env.physics.time!=0 or env.last_terminal:
        raise ValueError('Locomotion preparation did not restore the initial measured state')
    return observation,dict(phase='ready',seconds=time.monotonic()-started,discarded_steps=1,restored_initial_state=True)


def locomotion_worker(pipe,checkpoint,digest,device,expected_task):
    env=None
    try:
        pipe.send(dict(kind='progress',phase='loading locomotion actor'))
        from task_packages import load_locomotion_actor,_validate_contract
        from locomotion_env import LocomotionEnv,scene_fingerprint
        manifest=json.loads(Path(checkpoint).with_name('policy.json').read_text(encoding='utf-8'))
        _validate_contract(manifest,'g1-locomotion')
        scene,assets=scene_fingerprint()
        if manifest['model_sha256']!=scene or manifest['assets_sha256']!=assets:raise ValueError('Locomotion model scene/assets differ from this runtime')
        from environment_catalog import load_environment,normalize_environment_contract,environment_contract
        selected=normalize_environment_contract((expected_task or {}).get('environment_contract'))
        environment=load_environment(selected['id'])
        if environment_contract(environment)!=selected:raise ValueError('Locomotion execution environment revision differs from the request')
        env=LocomotionEnv(manifest['task'],seed=42,environment=environment)
        if env.controller_parameters()!=manifest['controller_parameters']:raise ValueError('Locomotion native-PD gains/effort differ from the packaged model')
        predictor=load_locomotion_actor(checkpoint,device=device)
        execution=dict(requested=device,device='cpu',precision='float32',backend='numpy safe actor',physics_engine=env.physics.identity,physics_contract=physics_contract('floating'),
            environment_contract=selected,trained_environment_contract=normalize_environment_contract(manifest.get('environment_contract')))
        command=(expected_task or {}).get('command') or manifest['task']['command']
        pipe.send(dict(kind='progress',phase='preparing locomotion physics kernels'))
        observation,execution['preparation']=prepare_locomotion(env,predictor,command)
        pipe.send(dict(kind='ready',policy_kind='locomotion',execution=execution))
        while True:
            message=pipe.recv()
            if message is None:break
            if message['kind']=='reset':
                pipe.send(dict(kind='reset',generation=message['generation']));continue
            value=message['value']
            if not value.get('initial'):
                if env.last_terminal:raise ValueError('Locomotion task ended; unload/load before another execution')
                action=predictor.predict(observation)
                observation,_,_,_,_=env.step(action)
            frame=env.snapshot();frame['source']='live module physics and policy'
            pipe.send(dict(kind='action',action=frame,sequence=value['sequence'],generation=message['generation']))
    except (EOFError,BrokenPipeError):pass
    except Exception as error:
        try:pipe.send(dict(kind='error',error=str(error)))
        except (EOFError,BrokenPipeError,OSError):pass
    finally:
        if env:env.close()
        pipe.close()


class LocomotionSession(PolicySession):
    def __init__(self,checkpoint,device,environment_contract=None,command=None):
        super().__init__(checkpoint,'',device,expected_task={'environment_contract':environment_contract,'command':command},_worker_target=locomotion_worker)

    def decode_action(self,message):
        frame=message['action']
        if not isinstance(frame,dict) or frame.get('base_mode')!='floating':raise ValueError('Expected floating measured state')
        json.dumps(frame,allow_nan=False)
        if len(frame.get('joint_positions',[]))!=33:raise ValueError('Locomotion joint count differs')
        return frame


class TaskModules:
    def __init__(self,runtime):
        from task_packages import ModuleRegistry
        self.runtime=runtime;self.registry=ModuleRegistry(runtime.root/'modules')
        self.executor=ThreadPoolExecutor(max_workers=1,thread_name_prefix='g1-module-files')
        self.future=None;self.operation=None;self.active=None;self.session=None;self.view=None
        self.phase='idle';self.error=None;self.started=None;self.run_started=None;self.running_seconds=0.
        self.sequence=0;self.result=None;self.audit=None
        self.workflow=None;self.target_selection=None;self.simulation_start=None
        self.control_start=None;self.control_end=None;self.request_state=None;self.held_seconds=0.
        self.grasp_evaluator=None;self.grasp_context=None;self.last_grasp_result=None
        self.policy_actions=0;self.projected_actions=0;self.projection_max_delta=0.;self.projection_max_fraction=0.
        self.policy_action_valid=True

    def require_idle_operation(self):
        if self.future:raise ValueError('A module file operation is still running')

    def background(self,kind,fn):
        self.require_idle_operation();self.operation=dict(id=uuid.uuid4().hex,phase='running',kind=kind)
        self.future=self.executor.submit(fn)
        return dict(message='Module operation started in background',kind=kind,operation_id=self.operation['id'])

    def check_control_available(self):
        r=self.runtime
        if r.store.active or r.agent or r.replay or r.observer or r.policy:raise ValueError('Finish recording and stop the existing policy/replay before loading a task module')
        if r.lease and time.monotonic()<r.lease['until']:raise ValueError('Release external control before loading a task module')

    def command(self,op,p):
        if op=='module/import':return self.background('import',lambda:self.registry.import_package(p['path']))
        if op=='module/load':
            self.check_control_available();self.require_idle_operation()
            if self.active:raise ValueError('Unload the current task module first')
            return self.background('load',lambda:self.registry.resolve(p['id']))
        self.require_idle_operation()
        if op=='module/configure':
            if self.active and self.active['id']==p['id']:raise ValueError('Unload this module before changing its configuration')
            return self.registry.configure(p['id'],p['config'])
        if op=='module/enable':
            if not isinstance(p.get('enabled'),bool):raise ValueError('enabled must be boolean')
            if not p['enabled'] and self.active and self.active['id']==p['id']:self.unload()
            return self.registry.set_enabled(p['id'],p['enabled'])
        if op=='module/remove':
            if self.active and self.active['id']==p['id']:self.unload()
            return self.background('remove',lambda:self.registry.remove(p['id']))
        if op=='module/quarantine':
            if self.active and self.active['id']==p['id']:raise ValueError('Unload this module before quarantine')
            return self.background('quarantine',lambda:self.registry.quarantine(p['id']))
        if op=='module/unload':self.unload();return dict(message='Task module unloaded')
        if op=='module/pause':self.pause();return dict(message='Task module paused')
        if op=='module/run':
            if not self.active or p.get('id')!=self.active['id']:raise ValueError('Load the selected module first')
            if self.phase not in ('ready','paused') or not self.session or self.session.status!='ready':raise ValueError('Task module is not ready')
            self.phase='running';self.run_started=time.monotonic();self.runtime.running=True
            return dict(message='Task module running')
        raise ValueError('Unknown module operation')

    def load(self,entry):
        if hasattr(self.runtime,'workspace'):
            from business_workspaces import guard_runner
            guard_runner(self.runtime.workspace,entry['runner'])
        self.check_control_available()
        if self.active:raise ValueError('Another module is already loaded')
        config=entry['config'];runner=entry['runner'];r=self.runtime
        if runner=='smolvla':
            task=entry['manifest']['task']
            from robot_profiles import require_policy_profile
            from robot_contracts import profile_id,require_robot_match,simulation_contract
            require_policy_profile(profile_id(task))
            hand_e=is_hand_e(task)
            scene=hand_e_selected_scene(r.sim) if hand_e else None
            require_robot_match(task,{'robot_contract':simulation_contract(r.sim)},verify_model=not hand_e)
            from environment_catalog import normalize_environment_contract
            if normalize_environment_contract(task.get('environment_contract'))!=normalize_environment_contract(getattr(r.sim,'environment_contract',None)):
                raise ValueError('Task module belongs to a different environment; load its scene before loading the model')
            from policy_session import validate_contract
            _,contract=validate_contract(entry['checkpoint'],r.sim.digest,task,**({'expected_scene':scene} if hand_e else {}))
            state=r.sim.state()
            require_physics_contract(state.get('physics_contract'),contract['physics_contract'])
            if normalize_observation_contract(state.get('observation_profile'))!=contract['observation_profile']:
                raise ValueError('Runtime camera observation profile differs from the task module')
            from task_workflows import resolve_workflow
            specification=resolve_workflow(task)
            self.workflow=specification;r.sim.reset();self.simulation_start=float(r.sim.time)
            self.target_selection=None;r.sim.target=None
            self.grasp_evaluator=None;self.grasp_context=None;self.last_grasp_result=None
            if specification['success']['kind']=='reach':
                side=specification['success']['side']
                if config.get('side',side)!=side:raise ValueError('Module arm differs from the frozen reach task')
                variation=specification['collection']['variation']
                lower=np.asarray(variation['target_offset_min_m'],dtype=float)
                upper=np.asarray(variation['target_offset_max_m'],dtype=float)
                offset=(lower+upper)/2
                position=(np.asarray(r.sim.pose(side)['position'])+offset).tolist()
                r.sim.target=dict(side=side,position=position)
                self.target_selection=dict(method='frozen-variation-center',side=side,offset_m=offset.tolist(),
                    position=position,variation=variation)
            elif specification['success']['kind']=='pick-place':
                side=specification['success']['side']
                if config.get('side',side)!=side:raise ValueError('Module arm differs from the frozen pick-place task')
                if hand_e:
                    from ur3_hand_e_grasp import setup_episode,HandEBlockEvaluator
                    self.grasp_context=setup_episode(r.sim,task,seed=specification['collection']['seed'],index=0)
                    self.grasp_evaluator=HandEBlockEvaluator(r.sim,task,self.grasp_context)
                else:
                    from grasp_task import setup_episode,GraspEvaluator
                    self.grasp_context=setup_episode(r.sim,task,seed=specification['collection']['seed'],index=0)
                    self.grasp_evaluator=GraspEvaluator(task,self.grasp_context)
                self.simulation_start=float(r.sim.time)
                self.target_selection=dict(method='frozen-pick-place-preset',context=self.grasp_context)
            self.session=PolicySession(entry['checkpoint'],r.sim.digest,config['device'],expected_task=task,**({'expected_scene':scene} if hand_e else {}))
        elif runner=='g1-locomotion':self.session=LocomotionSession(entry['checkpoint'],config['device'],getattr(r.sim,'environment_contract',None),config.get('command'))
        elif runner=='zealot-g1-reference25':
            from zealot_session import ZealotReferenceSession
            self.session=ZealotReferenceSession(entry['checkpoint'],config['device'],getattr(r.sim,'environment_contract',None),config.get('command'))
        elif runner in PPO_RUNNERS:
            spec=binding(runner);promotion=spec.promotion()
            if not promotion['available']:raise ValueError(promotion['reason'])
            self.session=getattr(spec.core('session'),spec.session_name)(entry['checkpoint'],config['device'],getattr(r.sim,'environment_contract',None),config.get('command'))
        else:raise ValueError('No installed runner for this task module')
        self.active=entry;self.phase='loading';self.error=None;self.started=time.monotonic();self.running_seconds=0.
        self.policy_action_valid=True
        self.sequence=0;self.result=None;r.collection=False;r.running=False;r.lease=None
        self.control_start=None;self.control_end=None;self.request_state=None;self.held_seconds=0.
        self.policy_actions=0;self.projected_actions=0;self.projection_max_delta=0.;self.projection_max_fraction=0.
        directory=r.root/'module-runs'/(time.strftime('%Y%m%d-%H%M%S')+'-'+uuid.uuid4().hex[:8])
        directory.mkdir(parents=True,exist_ok=False)
        self.audit=directory
        atomic_json(directory/'run.json',dict(module=entry['manifest'],config=config,status='loading',created=time.time(),
            evaluation_protocol=self.evaluation_protocol(),
            target_selection=self.target_selection if runner=='smolvla' else None))

    def evaluation_protocol(self):
        if self.workflow and self.workflow['success']['kind']=='pick-place':
            if self.active and is_hand_e(self.active['manifest']['task']):
                from ur3_hand_e_grasp import PROTOCOL
                return PROTOCOL
            from grasp_task import PICK_PLACE_EVALUATION_PROTOCOL
            return PICK_PLACE_EVALUATION_PROTOCOL
        return None

    def measure_grasp(self,*,terminal=False):
        if not self.active or self.active['runner']!='smolvla' or not self.grasp_evaluator:return None
        sim=self.runtime.sim
        try:
            measured=(self.grasp_evaluator.update(sim,valid_action=self.policy_action_valid,force_score=True) if terminal else
                      self.grasp_evaluator.observe_geometry(sim))
        except Exception as error:
            measured=dict(available=False,sim_time=float(sim.time),success=None,done=False,
                reason='Current pick-place measurement unavailable: '+str(error),
                geometry_quality=dict(available=False,quality_valid=False,reason=str(error)))
        self.last_grasp_result=measured
        if terminal:self.held_seconds=measured.get('held_seconds',0.)
        return measured

    def pause(self):
        if not self.active:return
        self.measure_grasp()
        if self.phase=='running' and self.run_started is not None:self.running_seconds+=time.monotonic()-self.run_started
        self.run_started=None
        if self.session:self.session.suspend()
        self.control_start=None;self.control_end=None;self.request_state=None
        if self.phase in ('running','ready'):self.phase='paused'
        self.runtime.running=False;self.runtime.sim.hold()

    def unload(self):
        measured=self.measure_grasp(terminal=True)
        if measured is not None:
            self.result=dict(self.result or {},grasp=measured,evaluation_protocol=self.evaluation_protocol(),
                termination='unloaded',termination_sim_time=float(self.runtime.sim.time))
            if measured.get('available') is False or measured.get('geometry_quality',{}).get('quality_valid') is False:
                self.result.update(success=False,reason=measured['reason'])
        self.pause()
        if self.session:self.session.close()
        if self.view:self.view.close()
        if self.audit:
            atomic_json(self.audit/'result.json',dict(phase=self.phase,error=self.error,result=self.result,unloaded=time.time(),running_seconds=self.running_seconds))
        self.active=None;self.session=None;self.view=None;self.phase='idle';self.audit=None
        self.workflow=None;self.target_selection=None;self.simulation_start=None
        self.grasp_evaluator=None;self.grasp_context=None;self.last_grasp_result=None

    def fail(self,error):
        self.policy_action_valid=False
        self.pause();self.phase='failed';self.error=str(error)
        if self.session:self.session.close()

    def step_seconds(self,default=.02):
        """The fixed-base owner consumes one accepted action for at most 0.1 s.

        Only SmolVLA owns this gate. A short final task interval may end between
        normal 20 ms owner ticks, just like the offline rollout's final step.
        """
        if not self.active or self.active['runner']!='smolvla':return default
        if self.phase!='running' or self.control_end is None:return 0.
        return min(default,max(0.,self.control_end-float(self.runtime.sim.time)))

    def can_advance_simulation(self,dt=.02):
        if not self.active or self.active['runner']!='smolvla':return True
        return self.step_seconds(dt)>1e-8

    def _finish_smolvla(self,reason,success,distance=None):
        measured=self.measure_grasp(terminal=True)
        if measured is not None:
            if measured.get('available') is False or measured.get('geometry_quality',{}).get('quality_valid') is False:
                reason=measured['reason'];success=False
            distance=measured.get('distance_m',distance)
        simulation=max(0.,float(self.runtime.sim.time)-self.simulation_start)
        previous=self.result;held=self.held_seconds
        self.pause();self.phase='completed'
        self.result=dict(reason=reason,success=success,sim_time=float(self.runtime.sim.time),simulation_seconds=simulation,
            held_seconds=held,distance_m=distance,requires_manual_review=self.workflow['success']['kind'] not in ('reach','pick-place'),
            target_selection=self.target_selection,previous=previous,evaluation_protocol=self.evaluation_protocol())
        if getattr(self,'last_grasp_result',None) is not None:self.result['grasp']=self.last_grasp_result
        self.result['action_projection_summary']=dict(actions=self.policy_actions,projected_actions=self.projected_actions,
            projected_fraction=self.projected_actions/self.policy_actions if self.policy_actions else 0.,
            max_abs_delta=self.projection_max_delta,max_range_fraction=self.projection_max_fraction)
        if self.audit:atomic_json(self.audit/'result.json',dict(phase=self.phase,result=self.result,running_wall_seconds=self.running_seconds))

    def _poll_smolvla(self,action):
        """Observe -> wait frozen -> act for 0.1 simulation seconds -> score.

        PolicySession generations reject late replies after pause/unload. The
        additional measured clock/sequence check catches any other owner that
        advances physics while this observation is awaiting its prediction.
        """
        if self.phase!='running':return
        r=self.runtime;now=float(r.sim.time);condition=self.workflow['success']
        simulation=max(0.,now-self.simulation_start)
        wall=self.running_seconds+time.monotonic()-self.run_started
        if wall>=self.active['config']['timeout_seconds']:
            self._finish_smolvla('Active wall budget exhausted',False);return
        if action is not None:
            if (self.request_state is None or self.control_end is not None
                    or self.request_state!=(r.sim.sequence,now)):
                raise ValueError('SmolVLA prediction no longer matches its frozen observation')
            projected=project_policy_action(action,robot_model=getattr(r.sim,'robot_model',None));bounded=projected['action'];projection=projected['projection']
            r.sim.apply_action(bounded)
            self.policy_action_valid=True
            self.policy_actions+=1;self.projected_actions+=int(projection['clipped'])
            self.projection_max_delta=max(self.projection_max_delta,projection['max_abs_delta'])
            self.projection_max_fraction=max(self.projection_max_fraction,projection['max_range_fraction'])
            self.control_start=now
            self.control_end=min(now+.1,self.simulation_start+condition['timeout_seconds'])
            self.request_state=None
            self.result=dict(sim_time=now,action=bounded,raw_action=projection['raw_action'],action_projection=projection,control_end_sim_time=self.control_end,
                simulation_seconds=simulation,success=None,target_selection=self.target_selection)
            if self.audit:
                with (self.audit/'actions.jsonl').open('a',encoding='utf-8') as stream:stream.write(json.dumps(self.result,allow_nan=False)+'\n')
        if self.control_end is not None:
            if condition['kind']=='pick-place':
                self.last_grasp_result=self.grasp_evaluator.update(r.sim,valid_action=True)
                self.held_seconds=self.last_grasp_result.get('held_seconds',0.)
                if self.last_grasp_result['done']:
                    self._finish_smolvla(self.last_grasp_result['reason'],self.last_grasp_result['success'],self.last_grasp_result.get('distance_m'));return
            if now+1e-8<self.control_end:return
            if now>self.control_end+1e-7:raise ValueError('SmolVLA simulation advanced beyond its action interval')
            interval=now-self.control_start
            self.control_start=None;self.control_end=None
            distance=None
            if condition['kind']=='reach':
                distance=float(np.linalg.norm(np.asarray(r.sim.pose(condition['side'])['position'])-r.sim.target['position']))
                within=distance<condition['tolerance_m']
                self.held_seconds=self.held_seconds+interval if within else 0.
                if within and self.held_seconds+1e-9>=condition['hold_seconds']:
                    self._finish_smolvla('Frozen reach condition satisfied',True,distance);return
            elif condition['kind']=='pick-place':
                distance=self.last_grasp_result.get('distance_m')
            if simulation+1e-8>=condition['timeout_seconds']:
                self._finish_smolvla('Task simulation budget exhausted',False if condition['kind'] in ('reach','pick-place') else None,distance);return
        if simulation+1e-8>=condition['timeout_seconds']:
            self._finish_smolvla('Task simulation budget exhausted',False if condition['kind'] in ('reach','pick-place') else None);return
        if self.session.pending:return
        if is_hand_e(self.active['manifest']['task']):
            value=hand_e_prediction_input(r.sim,self.active['manifest']['task']['instruction'])
        else:
            state=r.sim.state()
            value=dict(sequence=r.sim.sequence,state=r.sim.observation().tolist(),
                images=[r.sim.render(n) for n in ('head','left_wrist','right_wrist')],
                instruction=self.active['manifest']['task']['instruction'],physics_contract=state['physics_contract'],
                observation_profile=state['observation_profile'],environment_contract=state.get('environment_contract'),
                robot_contract=state.get('robot_contract'),sensor_sampling_contract=state.get('sensor_sampling_contract'))
        if self.session.submit(value):self.request_state=(r.sim.sequence,now)

    def poll(self):
        r=self.runtime
        if self.future and self.future.done():
            future=self.future;self.future=None
            try:
                result=future.result()
                if self.operation['kind']=='load':self.load(result)
                self.operation.update(phase='completed',message='Module operation completed')
                if self.operation['kind']=='quarantine':
                    self.operation.update(message=result['message'],result=result)
            except Exception as error:self.operation.update(phase='failed',error=str(error))
            if getattr(r,'inventory',None):
                if self.operation['phase']=='completed' and self.operation['kind'] in ('import','quarantine') and isinstance(result,dict) and result.get('id'):
                    r.inventory.request_refresh(published=(self.registry.root/result['id'],))
                else:r.inventory.request_refresh()
        if not self.active:return
        try:
            result=self.session.poll()
            if self.session.status=='failed':raise ValueError(self.session.error)
            if self.phase=='loading' and self.session.status=='ready':self.phase='ready'
            if self.active['runner']=='smolvla':self._poll_smolvla(result);return
            if result is not None:
                if self.active['runner'] in ('g1-locomotion','zealot-g1-reference25',*PPO_RUNNERS):
                    from observation import LiveModuleView
                    if self.view is None:
                        if self.active['runner']=='zealot-g1-reference25':
                            from zealot_scene import LiveReferenceView
                            self.view=LiveReferenceView(result)
                        elif self.active['runner'] in PPO_RUNNERS:
                            spec=binding(self.active['runner'])
                            self.view=getattr(spec.core('scene'),spec.live_view_name)(result)
                        else:self.view=LiveModuleView(result,r.sim.assembly['cameras'])
                    else:self.view.update(result)
                    self.result=dict(sim_time=result['sim_time'],terminal=result['terminal'],reason=result['terminal_reason'])
                    if self.audit:
                        with (self.audit/'states.jsonl').open('a',encoding='utf-8') as stream:stream.write(json.dumps(result,allow_nan=False)+'\n')
                    if result['terminal']:
                        self.pause();self.phase='failed' if result['terminal_reason']=='fall' else 'completed'
                        if self.phase=='failed':self.error='Robot fell during task execution'
            if self.active['runner'] in ('g1-locomotion','zealot-g1-reference25',*PPO_RUNNERS) and self.phase=='ready' and self.sequence==0:
                if self.session.submit(dict(sequence=0,initial=True)):self.sequence=1
            if self.phase=='running':
                elapsed=self.running_seconds+time.monotonic()-self.run_started
                reference=self.active['runner'] in ('zealot-g1-reference25',*PPO_RUNNERS)
                expired=((self.result or {}).get('sim_time',0.)>=self.active['config']['timeout_seconds']
                         if reference else elapsed>=self.active['config']['timeout_seconds'])
                if expired:
                    self.pause();self.phase='completed';self.result=dict(reason='Configured time budget ended',previous=self.result)
                elif self.active['runner'] in ('g1-locomotion','zealot-g1-reference25',*PPO_RUNNERS):
                    if self.session.submit(dict(sequence=self.sequence)):self.sequence+=1
        except Exception as error:self.fail(error)

    def state(self):
        if not self.active:return None
        running=self.running_seconds+(time.monotonic()-self.run_started if self.phase=='running' and self.run_started is not None else 0.)
        simulation=(self.result or {}).get('sim_time')
        if simulation is None:simulation=((self.result or {}).get('previous') or {}).get('sim_time')
        vla=self.active['runner']=='smolvla'
        if vla:simulation=max(0.,float(self.runtime.sim.time)-self.simulation_start)
        return dict(id=self.active['id'],phase=self.phase,error=self.error,actions=self.session.actions if self.session else 0,
                    elapsed_seconds=round(time.monotonic()-self.started,2),running_wall_seconds=round(running,3),
                    simulation_seconds=simulation,
                    realtime_factor=(round(simulation/running,3) if simulation is not None and running>0 else None),
                    timeout_semantics=('50 Hz physical simulation budget; ending the budget does not certify task success' if self.active['runner'] in ('zealot-g1-reference25',*PPO_RUNNERS) else
                                       'Frozen task simulation budget; configured timeout_seconds is an active wall watchdog; inference waits freeze physics' if vla else
                                       'Active wall-clock budget; policy/environment termination is reported separately'),
                    control_period_seconds=.1 if vla else None,control_end_sim_time=self.control_end if vla else None,
                    inference_pending=self.session.pending if self.session else False,target_selection=self.target_selection if vla else None,
                    task_simulation_timeout_seconds=self.workflow['success']['timeout_seconds'] if vla else None,
                    result=self.result,runner=self.active['runner'],config=dict(self.active['config']),execution=self.session.execution if self.session else None,
                    evaluation_protocol=self.evaluation_protocol())

    def close(self):
        self.unload();self.executor.shutdown(wait=False,cancel_futures=True)
