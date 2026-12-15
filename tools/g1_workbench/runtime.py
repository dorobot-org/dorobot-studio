"""Loopback runtime. HTTP queues commands to the Nexus simulation owner."""
import argparse
import base64
import copy
from concurrent.futures import Future, TimeoutError
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
import queue
import socket
import threading
import time
import traceback
import uuid
from pathlib import Path
from urllib.parse import urlparse
import numpy as np
from assets import ROOT
from dataset import Store, atomic_json, identifier
from jobs import Jobs
from simulation import Simulation, CAMERAS, png
from identity import runtime_identity
from physics_contract import physics_contract, require_physics_contract
from scene_profiles import observation_contract, normalize_observation_contract
from rendering import normalize_viewport_size
from publication_encoding import encode_published_state

DEFAULT_TASK = 'g1-nexus-reach-left'


def wait_tick(stop, deadline):
    """Pace display/control without Windows' coarse condition-wait timer.

    Python 3.11+ sleep uses a high-resolution waitable timer on Windows.
    The bounded sleep keeps shutdown responsive without changing the process
    or system timer resolution. Other platforms retain interruptible waits.
    """
    remaining=max(0.,deadline-time.perf_counter())
    if os.name=='nt':
        if remaining and not stop.is_set():time.sleep(min(remaining,.02))
    else:stop.wait(remaining)


class Runtime:
    def __init__(self, root,port=4781,*,workspace='manipulation',legacy_root=None,initial_selection=None,resource_scan=None):
        self.initial_selection=initial_selection
        from metadata_inventory import CatalogueReads
        self.resource_scan=resource_scan if resource_scan is not None else CatalogueReads()
        try:self._initialize(root,port,workspace,legacy_root)
        except Exception as failure:
            for name in ('workflows','inventory','operators','orchestration','sampling','preview','modules','jobs'):
                resource=getattr(self,name,None)
                if resource is not None:
                    try:resource.close()
                    except Exception as cleanup:failure.add_note(f'{name} cleanup: {cleanup}')
            raise

    def _initialize(self,root,port,workspace,legacy_root):
        from business_workspaces import workspace_info
        self.workspace=workspace_info(workspace)['id'];self.legacy_root=Path(legacy_root) if legacy_root is not None else None
        self.root=Path(root); self.store=Store(root); self.jobs=Jobs(self.root/'jobs',recover=workspace!='showcase')
        if workspace=='manipulation':
            try:(self.root/'tasks'/(DEFAULT_TASK+'.json')).stat()
            except FileNotFoundError:self.store.save_task(DEFAULT_TASK,'Left gripper reach (Nexus)','Move the left gripper to the red target.')
            except PermissionError:pass  # Catalogue reports this task; another selected scene can still load.
        self.identity=runtime_identity(root)
        from capture_results import CaptureResults
        self.capture_results=CaptureResults(self.root);self._capture_operations={}
        from scene_runtime import Scenes
        self.scenes=self.create_scene_registry(self.initial_selection)
        if self.initial_selection:self.resource_scan.denied.pop(self.initial_selection.get('robot_profile_id'),None)
        from module_runtime import TaskModules
        self.modules=TaskModules(self)
        self.queue=queue.Queue(maxsize=128); self.lock=threading.Lock(); self.snapshot=dict(self.identity,phase='loading'); self.snapshot_wire=None; self.images={}
        self.frame_ready=threading.Condition(self.lock)
        self._display_interest=time.perf_counter()
        from display_pose import DisplayPublication
        self.display_publication=DisplayPublication(self.workspace)
        self.startup=dict(phase='loading',seconds=0.)
        from preview import PreviewPump
        self.preview=PreviewPump(on_overview=self._publish_overview_image);self.preview_status={};self.preview_frames={}
        self._preview_context=None;self._preview_tick=None
        from sampling import SamplingWriter
        self.sampling=SamplingWriter(root);self.sampling_token=None;self.sampling_future=None
        self._deferred_replies=[];self._agent_future=None
        self.collection_stopping=False;self._collection_stop_future=None;self._collection_stop_inner=None
        self._sampling_started=None;self._sampling_start_sim=0.
        self._sampling_wait_since=None;self._sampling_wait_total=0.
        self.control_revision=0;self.orchestration_url=f'http://127.0.0.1:{port}/api/workspaces/{workspace}'
        from orchestration import Orchestrator
        self.orchestration=Orchestrator(self)
        from external_operators import ExternalOperators
        self.operators=ExternalOperators(self)
        from operator_control import ControlLease
        self.operator_control=ControlLease(self)
        from metadata_inventory import MetadataInventory
        self.resource_scan.denied.update(self.jobs.startup_reads.denied)
        def read_inventory(root):
            from business_workspaces import read_workspace_metadata
            scan=self.resource_scan
            modules=self.modules.registry.list(scan) if self.workspace!='showcase' else []
            result=read_workspace_metadata(root,self.workspace,self.legacy_root,scan=scan)
            result['modules']=modules
            issues=[*scan.issues,*self.jobs.startup_reads.issues]
            result['issues']=list({(i['collection'],i['resource_id'],i['path'],i['code']):i for i in issues}.values())
            return result
        self.inventory=MetadataInventory(self.root,reader=read_inventory,scan=self.resource_scan)
        from workflow_runtime import Workflows
        self.workflows=Workflows(self)
        self.stop=threading.Event(); self.ready=threading.Event(); self.error=None; self.thread=threading.Thread(target=self.run,name='g1-physics')
        self.thread.start()

    def create_scene_registry(self,selection):
        from scene_runtime import Scenes
        return Scenes(self,selection)

    def request(self, op, payload):
        if getattr(self,'stop',None) is not None and self.stop.is_set():raise ValueError('Runtime is shutting down')
        from business_workspaces import guard_command
        payload=guard_command(getattr(self,'workspace','manipulation'),op,payload)
        if op=='agent/result':return self.capture_results.query(payload)
        if op=='metadata/recheck':
            if payload:raise ValueError('A metadata recheck does not accept parameters')
            return dict(generation=self.inventory.request_refresh(retry_denied=True))
        if op.startswith('orchestration/') and op not in ('orchestration/dispatch','orchestration/halt'):
            return self.orchestration.command(op,payload)
        future=Future();future.abandoned=threading.Event()
        try:
            with self.lock:
                if self.stop.is_set():raise ValueError('Runtime is shutting down')
                self.queue.put_nowait((op,payload,future))
        except queue.Full: raise ValueError('Runtime command queue full')
        try: return future.result(timeout=15)
        except TimeoutError:
            future.abandoned.set();future.cancel(); raise ValueError('Runtime command timed out; check sampling state before retrying')

    def command(self, op, p):
        if op in ('operator/native','operator/native/status','operator/native/revoke','operator/observe'):
            return self.operator_control.command(op,p)
        orchestration=getattr(self,'orchestration',None)
        if orchestration and op=='orchestration/dispatch':
            return orchestration.dispatch(p,self._approved_command)
        if orchestration and op=='orchestration/halt':
            if not orchestration.active or p.get('id')!=orchestration.active['id']:raise ValueError('Execution ID no longer owns this runtime')
            if self.native_motion:
                self.native_motion.cancel();self.native_motion=None;self.native_result.update(phase='cancelled',message='Orchestration stopped')
            if self.modules.active:self.modules.pause()
            self.running=False;self.sim.hold();self.lease=None;self.control_revision+=1
            external=self.operators.state() or {}
            if external.get('control_owned'):self.operators.command('operator/cancel',{'id':external['id']})
            return dict(message='Local orchestration motion stopped',remote_control_owned=bool((self.operators.state() or {}).get('control_owned')))
        from workflow_runtime import READ_ONLY_CONTROL
        if orchestration and orchestration.executing() and op not in ('view','shutdown') and op not in READ_ONLY_CONTROL:
            if op in ('pause','operator/cancel'):
                orchestration.command('orchestration/cancel',{'id':orchestration.active['id']})
                return dict(message='Execution cancellation requested; no later steps will run')
            raise ValueError('An approved Dora sequence owns control; cancel it before using another control path')
        return self._approved_command(op,p)

    def _approved_command(self,op,p):
        operators=getattr(self,'operators',None)
        from workflow_runtime import READ_ONLY_CONTROL
        if operators and (operators.state() or {}).get('control_owned') and op not in ('view','operator/cancel','shutdown') and op not in READ_ONLY_CONTROL:
            raise ValueError('External operator execution has not stopped; confirm cancellation before another control operation')
        result=self._command(op,p)
        if op!='view':
            if op not in READ_ONLY_CONTROL:self.control_revision=getattr(self,'control_revision',0)+1
            if getattr(self,'inventory',None):
                if op in ('module/configure','module/enable'):self.inventory.request_refresh(published=(self.modules.registry.root/p['id'],))
                else:self.inventory.request_refresh()
        return result

    def _require_capture_scope(self,task,environment,*,workflow=None,automatic=False):
        """Default admission remains the frozen task qualification contract."""
        from robot_profiles import require_capture_scope
        return require_capture_scope(task,environment,workflow=workflow,automatic=automatic)

    def _policy_controls_simulation(self):
        """Subclasses may keep weights resident while another controller owns time."""
        return self.policy is not None

    def _command(self, op, p):
        from business_workspaces import guard_command
        p=guard_command(getattr(self,'workspace','manipulation'),op,p)
        if op=='agent/result':return self.capture_results.query(p)
        if op in ('collection/start','episode/begin','agent/start','task/save'):
            from environment_catalog import require_capture_layout
            require_capture_layout(getattr(self.sim,'environment_contract',None))
        s=self.sim
        if getattr(self,'collection_stopping',False) and op in ('collection/start','agent/start','episode/begin','control','run','home'):
            raise ValueError('Collection is stopping; wait for accepted frames to become durable')
        scenes=getattr(self,'scenes',None)
        if scenes and op.startswith('scene/'):return scenes.command(op,p)
        cancel_pending_model=(op=='workflow/model/unload' and getattr(getattr(self,'workflows',None),'pending_model',None) is not None)
        if scenes and scenes.busy and op not in ('view','shutdown') and not cancel_pending_model:raise ValueError('Wait for the scene load operation to finish')
        if op.startswith('workflow/'):
            return self.workflows.command(op,p)
        if op.startswith('operator/'):
            if op=='operator/run' and (self.store.active or self.collection or self.agent or self.replay or self.policy or self.observer or self.native_motion or self.modules.active or self.modules.future or (self.lease and self.lease['until']>time.monotonic())):
                raise ValueError('Finish capture and release the active controller or model before running an external task')
            return self.operators.command(op,p)
        if self.native_motion and op in ('module/load','control','collection/start','episode/begin','agent/start','policy/load','replay','episode/replay'):
            raise ValueError('Finish the native motion or cancel it with Home before taking another control path')
        if op.startswith('module/'):return self.modules.command(op,p)
        if self.modules.future and self.modules.operation['kind']=='load' and op in ('control','collection/start','episode/begin','agent/start','policy/load','replay','episode/replay'):
            raise ValueError('Wait for module preparation to finish before taking control')
        if op=='native/execute':
            from native_actions import catalogue,NativeMotion
            operation=p.get('operation');arguments=p.get('arguments',{})
            if not isinstance(arguments,dict):raise ValueError('Operation arguments must be an object')
            item=next((item for item in catalogue(self) if item['id']==operation),None)
            if item is None:raise ValueError('Unknown native operation; no action was executed')
            if not item['available']:raise ValueError(item['reason'])
            if operation in ('home','pause','resume'):
                if arguments:raise ValueError('This operation takes no arguments')
                return self._command('run' if operation=='resume' else operation,{})
            motion=NativeMotion(s,arguments)
            self.native_motion=motion;self.native_result=dict(motion.state(),id=uuid.uuid4().hex)
            self.error=None;self.running=True
            return dict(message='End-effector target accepted; await measured completion',operation=self.native_result)
        if self.modules.active and op in ('control','collection/start','episode/begin','agent/start','policy/load','replay','episode/replay'):
            raise ValueError('Unload the active task module before taking another control path')
        if self.observer and op in ('control','collection/start','episode/begin','agent/start','policy/load'):
            raise ValueError('Recorded observation is active. Use Home to return to the live manipulation scene first')
        if op=='home':
            if self.store.active: raise ValueError('Finish/discard episode before resetting time')
            if self.modules.future and self.modules.operation['kind']=='load':raise ValueError('Wait for module loading, then unload it before Home')
            self.invalidate_preview()
            if self.native_motion:
                self.native_motion.cancel();self.native_motion=None
                self.native_result.update(phase='cancelled',message='Cancelled by Home')
            if self.modules.active:self.modules.unload()
            if self.policy: self.policy.close(); self.policy=None
            if self.observer:self.observer.close(); self.observer=None
            self.agent=None; self.replay=None; self.lease=None; self.error=None; s.reset(); self.running=False; return {'message':'Home restored'}
        if op=='run' and getattr(self,'sampling_token',None):
            raise ValueError('Recording controls its simulation clock; finish or discard the episode first')
        if op=='control' and getattr(self,'sampling_token',None) and (self.sampling.status()['error'] or self.sampling.status()['phase']=='draining'):
            raise ValueError('Capture is stopped or draining; finish/discard before moving')
        if op=='run':
            if self.modules.active:return self.modules.command('module/run',{'id':self.modules.active['id']})
            if getattr(s,'asset_preview',False) and not self.observer:raise ValueError('Load a compatible model before running; this is an asset preview')
            if self.native_motion:self.native_result.update(phase='running',message='Native motion resumed')
            if self.policy and self.policy.status!='ready':raise ValueError('Policy is not ready: '+str(self.policy.error or self.policy.status))
            if self.observer and self.observer.index==len(self.observer.frames)-1:
                self.observer.index=0; self.observer.play_time=self.observer.times[0]
            if self.observer:self.observer_tick=time.monotonic()
            self.error=None; self.running=True; return {'message':'Observation playing' if self.observer else 'Running at real-time pace'}
        if op=='pause':
            if self.store.active: raise ValueError('Finish the episode before pausing')
            if self.modules.active:self.modules.pause()
            self.running=False
            if self.native_motion:self.native_result.update(phase='paused',message='Native motion paused; Run resumes the same target')
            if self.lease:s.hold()
            self.lease=None
            if self.policy:self.policy.suspend()
            return {'message':'Paused'}
        if op=='view':
            camera=self.overview_camera()
            changes={}
            if set(p)-{'azimuth','elevation','distance','lookat','appearance','viewport_size','show_grid','follow_robot','follow_offset','camera_owner'}:raise ValueError('Unknown overview camera parameter')
            if 'camera_owner' in p and p['camera_owner']!=self._overview_owner_token:
                raise ValueError('Overview camera owner changed; refresh state before navigating')
            follow_view=self.modules.view
            if not callable(getattr(follow_view,'camera_follow_state',None)):follow_view=None
            available=bool(follow_view and follow_view.camera_follow_state()['follow_available'])
            if 'follow_robot' in p and type(p['follow_robot']) is not bool:
                raise ValueError('follow_robot must be boolean')
            following=p.get('follow_robot',bool(available and follow_view.follow_robot))
            if following and not available:raise ValueError('Follow robot is available only for a live locomotion view')
            if following and 'lookat' in p:
                raise ValueError('A following camera requires follow_offset, not an absolute lookat from an older snapshot')
            offset=None
            if 'follow_offset' in p:
                if not following:raise ValueError('Enable follow_robot before setting follow_offset')
                offset=np.asarray(p['follow_offset'],dtype=float)
                if offset.shape!=(3,) or not np.isfinite(offset).all() or np.linalg.norm(offset)>10000:
                    raise ValueError('Invalid follow camera offset')
            if following:
                target=follow_view.follow_anchor+(follow_view.follow_offset if offset is None else offset)
                if not np.isfinite(target).all() or np.linalg.norm(target)>10000:raise ValueError('Invalid follow camera target')
            if 'viewport_size' in p:changes['viewport_size']=normalize_viewport_size(p['viewport_size'])
            if 'show_grid' in p:
                if type(p['show_grid']) is not bool:raise ValueError('show_grid must be boolean')
                changes['show_grid']=p['show_grid']
            if 'appearance' in p:
                if p['appearance'] not in ('day','night'):
                    raise ValueError('Overview appearance must be day or night')
                changes['appearance']=p['appearance']
            for key,lo,hi in [('azimuth',-360,360),('elevation',-85,85),('distance',.15,50)]:
                if key in p:
                    if isinstance(p[key],bool):raise ValueError(f'Invalid {key}')
                    value=float(p[key])
                    if not np.isfinite(value) or not lo<=value<=hi: raise ValueError(f'Invalid {key}')
                    changes[key]=value
            if 'lookat' in p:
                value=np.asarray(p['lookat'],dtype=float)
                if value.shape!=(3,) or not np.isfinite(value).all() or np.linalg.norm(value)>10000: raise ValueError('Invalid view target')
                changes['lookat']=value
            # Validate the entire request before changing the camera. Relative
            # offsets do not contain a stale pelvis position when UI rotation,
            # zoom or pan races the next measured locomotion frame.
            if available:
                if 'follow_robot' in p:follow_view.set_camera_follow(following)
                if offset is not None:follow_view.set_camera_offset(offset)
                if 'lookat' in changes:follow_view.set_camera_target(changes.pop('lookat'))
            for key,value in changes.items():setattr(camera,key,value)
            if 'appearance' in changes:self._overview_appearance=changes['appearance']
            if 'show_grid' in changes:self._overview_show_grid=changes['show_grid']
            if 'viewport_size' in changes:
                self._overview_viewport_size=changes['viewport_size']
                self._overview_requested_viewport_size=tuple(p['viewport_size'])
            self.overview_revision+=1
            return {'message':'View updated','overview_view':self.overview_state()}
        if op=='control':
            if self.agent or self.replay or self.policy: raise ValueError('Stop agent/replay/policy before taking manual control')
            owner=identifier(p.get('source','manual')); seq=p.get('sequence')
            if isinstance(seq,bool) or not isinstance(seq,int) or seq<0: raise ValueError('A nonnegative integer command sequence is required')
            now=time.monotonic()
            if self.lease and now<self.lease['until'] and self.lease['source']!=owner: raise ValueError('Another controller holds the input lease')
            if seq<=self.sequences.get(owner,-1): raise ValueError('Stale or duplicate control sequence')
            s.command(p['joints']); self.sequences[owner]=seq
            self.lease=dict(source=owner,until=now+.5); self.running=True
            return {'accepted_sequence':seq}
        if op=='task/save':
            from robot_contracts import simulation_contract
            from robot_profiles import UR3_HAND_E_ID
            if simulation_contract(s)['profile_id']==UR3_HAND_E_ID:
                from robot_contracts import hand_e_selected_scene
                from task_workflows import default_workflow
                operation=hand_e_selected_scene(s)['operation_contract']
                return self.store.save_task(p['id'],p['title'],p['instruction'],
                    environment_contract=s.environment_contract,physics_contract=operation['physics_contract'],
                    observation_profile=s.state()['observation_profile'],robot_contract=simulation_contract(s),
                    workflow=default_workflow('freeform'),operation_contract=operation)
            return self.store.save_task(p['id'],p['title'],p['instruction'],environment_contract=getattr(s,'environment_contract',None),robot_contract=simulation_contract(s))
        if op=='collection/start':
            if self.store.active: raise ValueError('Finish current episode first')
            if self.policy or self.agent or self.replay:raise ValueError('Stop policy, agent or replay before changing the collection session')
            task=self.store.task(p['task_id'])
            from robot_contracts import require_robot_match,simulation_contract
            require_robot_match(task,{'robot_contract':simulation_contract(s)},verify_model=True,
                prepared_model=getattr(getattr(s,'robot_model',None),'prepared',None))
            self._require_capture_scope(task,getattr(s,'environment_contract',{}))
            from robot_profiles import UR3_HAND_E_ID
            if getattr(getattr(s,'robot_model',None),'profile',None)==UR3_HAND_E_ID:
                from ur3_hand_e_release import require_task_operation
                require_task_operation(task,s.robot_model.operation_contract)
            from environment_catalog import normalize_environment_contract
            if normalize_environment_contract(task.get('environment_contract'))!=normalize_environment_contract(getattr(s,'environment_contract',None)):
                raise ValueError('Task belongs to another environment; load that scene or create a new task id')
            require_physics_contract(task.get('physics_contract'),s.state()['physics_contract'])
            if normalize_observation_contract(task.get('observation_profile'))!=s.state()['observation_profile']:
                raise ValueError('Task sensor profile differs from this Nexus runtime; create a compatible task without rewriting legacy recordings')
            self.task_id=p['task_id']; self.collection=True
            self._collection_stop_future=None;self._collection_stop_inner=None
            return {'message':'Collection session ready; begin an episode or start the agent'}
        if op=='collection/stop':
            return self.stop_collection()
        if op=='episode/begin':
            if not self.collection: raise ValueError('Start/resume a collection session first')
            if self.policy or self.agent or self.replay:raise ValueError('Stop automated control before beginning a manual episode')
            if self.lease and time.monotonic()<self.lease['until'] and self.lease['source']!=p.get('source','manual'):
                raise ValueError('Episode source must match the active control owner')
            return self.begin_sampling(p.get('source','manual'))
        if op=='episode/end':
            self.agent=None;return self.finish_sampling(p.get('keep',True),p.get('success'))
        if op=='episode/review':
            if getattr(self,'sampling_token',None):raise ValueError('Finish capture before reviewing episodes')
            return self.store.update_episode(p['id'],p['status'])
        if op=='episode/replay':
            if self.store.active or self.agent or self.policy: raise ValueError('Finish collection and stop policy before replay')
            if self.lease and time.monotonic()<self.lease['until']:raise ValueError('Release external control before replay')
            if self.observer:self.observer.close(); self.observer=None
            eid=identifier(p['id']); directory=self.root/'episodes'/eid
            meta=json.loads((directory/'episode.json').read_text(encoding='utf-8'))
            from environment_catalog import normalize_environment_contract
            if normalize_environment_contract(meta.get('environment_contract'))!=normalize_environment_contract(getattr(s,'environment_contract',None)):
                raise ValueError('Episode belongs to another environment; load its scene before replay')
            require_physics_contract(meta.get('physics_contract'),s.state()['physics_contract'])
            if normalize_observation_contract(meta.get('observation_profile'))!=s.state()['observation_profile']:
                raise ValueError('Episode sensor profile differs from this Nexus runtime')
            if meta['status']!='saved' or meta['model_sha256']!=s.digest: raise ValueError('Episode must be saved and match the current assembly')
            frames=[json.loads((directory/f'{i:06d}.json').read_text(encoding='utf-8')) for i in range(meta['frames'])]
            self.invalidate_preview();s.reset(); self.replay=dict(frames=frames,index=0); self.running=True
            return {'message':'Replaying the saved episode control sequence', 'episode_id':eid}
        if op=='agent/start':
            if self.policy: raise ValueError('Stop loaded policy before agent collection')
            if self.replay:raise ValueError('Stop replay before agent collection')
            if self.lease and time.monotonic()<self.lease['until']:raise ValueError('Release external control before agent collection')
            if self.store.active: raise ValueError('Finish current episode first')
            if not self.collection: raise ValueError('Start collection first')
            count=p.get('episodes',5); side=p.get('side','left')
            limit=100000 if 'workflow' in p else 100
            if type(count) is not int or not 1<=count<=limit or side not in ('left','right'): raise ValueError(f'Expected 1..{limit} episodes and left/right side')
            from task_packages import _task_side
            task=self.store.task(self.task_id)
            if _task_side(task)!=side:
                raise ValueError('IK reach demonstrations require an instruction naming exactly the selected left/right arm (English or Chinese); ambiguous or dual-arm tasks are unsupported')
            seed=p.get('seed',42)
            if type(seed) is not int or not 0<=seed<2**32:raise ValueError('Agent seed must be an unsigned 32-bit integer')
            stop_on_failure=p.get('stop_on_failure',False)
            if type(stop_on_failure) is not bool:raise ValueError('stop_on_failure must be boolean')
            specification=None
            if 'workflow' in p:
                from task_workflows import normalize_workflow
                specification=normalize_workflow(p['workflow'],instruction=task['instruction'],physics=task.get('physics_contract'))
                if specification['success'].get('side')!=side:raise ValueError('Agent arm differs from the selected task')
            elif task.get('workflow',{}).get('success',{}).get('kind')=='pick-place':
                from task_workflows import resolve_workflow
                specification=resolve_workflow(task)
            self._require_capture_scope(task,getattr(s,'environment_contract',{}),workflow=specification,automatic=True)
            self.agent=dict(remaining=count,side=side,seed=seed,index=0,phase='new',stop_on_failure=stop_on_failure)
            if specification:self.agent.update(workflow=specification,successes=0,failures=0,max_attempts=count*3)
            self._grasp_teacher=None
            if specification and specification['success']['kind']=='pick-place':
                from task_workflows import UR3_BLOCK_TEMPLATE
                hand_e_block=specification['template_id']==UR3_BLOCK_TEMPLATE
                if hand_e_block:
                    from ur3_hand_e_grasp import SCENE
                else:
                    from grasp_task import SCENE
                if s.environment['id']!=SCENE:
                    self.agent=None;raise ValueError('Load the nearbench scene before collecting physical pick-place demonstrations')
                counts=[0]*5
                for episode in self.store.episodes(task['id']):
                    context=episode.get('collection_context') or {};position=context.get('position_index')
                    if episode.get('success') is True and type(position) is int and 0<=position<5:counts[position]+=1
                quota=specification['collection']['target_episodes']//5
                remaining=sum(max(0,quota-value) for value in counts)
                if not remaining:self.agent=None;raise ValueError('Balanced pick-place demonstration target already reached')
                self.agent.update(remaining=min(count,remaining),position_successes=counts,position_quota=quota,
                                  hand_e_block=hand_e_block)
            try:operation_id=self.capture_results.start(task,count,seed)
            except Exception:
                self.agent=None;raise
            self.agent['operation_id']=operation_id
            self.error=None;self.running=True
            return {'message':'Agent collection started','operation_id':operation_id}
        if op=='agent/stop':
            return self.stop_agent_capture()
        if op=='validate': return self.jobs.start('validate',{'task_id':p['task_id']},self.root)
        if op=='job/start': return self.jobs.start(p['kind'],p.get('config',{}),self.root)
        if op=='job/cancel': return self.jobs.cancel()
        if op=='policy/load':
            if self.store.active or self.agent: raise ValueError('Finish collection before loading a policy')
            if self.replay:raise ValueError('Stop replay with Home before loading a policy')
            if self.lease and time.monotonic()<self.lease['until']:raise ValueError('Release external control before loading a policy')
            task=self.store.task(p.get('task_id',self.task_id))
            from environment_catalog import normalize_environment_contract
            if normalize_environment_contract(task.get('environment_contract'))!=normalize_environment_contract(getattr(s,'environment_contract',None)):
                raise ValueError('Task policy belongs to another environment; load its scene before loading the model')
            if p.get('instruction',task['instruction'])!=task['instruction']:
                raise ValueError('Save the task instruction before loading a policy')
            side=p.get('side','left')
            if side not in ('left','right'): raise ValueError('Unknown arm')
            path=Path(p['checkpoint']).resolve()
            if not path.exists(): raise ValueError('Checkpoint does not exist')
            from robot_contracts import require_robot_match,simulation_contract,profile_id
            from robot_profiles import require_policy_profile
            require_policy_profile(profile_id(task))
            require_robot_match(task,{'robot_contract':simulation_contract(s)},verify_model=True)
            from policy_session import validate_contract
            validate_contract(path,s.digest,task)
            if self.policy: self.policy.close()
            from policy_session import PolicySession
            s.reset(); self.task_id=task['id']; self.collection=False; self.lease=None; self.error=None
            s.target=dict(side=side,position=(np.array(s.pose(side)['position'])+[.065,0,.065]).tolist())
            self.policy=PolicySession(str(path),s.digest,p.get('device','auto'),expected_task=task); self.replay=None; self.running=False
            self.policy_instruction=task['instruction']
            return {'message':'Loading policy in a separate process; press Run after it is ready'}
        if op=='policy/stop':
            if self.policy: self.policy.close(); self.policy=None
            self.running=False; s.hold(); return {'message':'Policy stopped'}
        if op=='replay':
            if self.store.active: raise ValueError('Finish episode first')
            if self.policy or self.agent:raise ValueError('Stop policy/agent before observing a test')
            if self.lease and time.monotonic()<self.lease['until']:raise ValueError('Release external control before observing a test')
            # Only reports produced by this runtime may be replayed; no arbitrary file reads.
            jid=identifier(p['job_id']); index=int(p.get('episode',0))
            path=self.root/'jobs'/jid/f'rollout-{index:03d}.json'
            if not path.is_file() and getattr(self,'workspace',None)=='rl' and self.legacy_root:
                from business_workspaces import legacy_rl_report
                path=legacy_rl_report(self.legacy_root,jid,index)
            frames=json.loads(path.read_text(encoding='utf-8'))
            if frames and frames[0].get('base_mode')=='floating':
                from observation import create_playback
                observer=create_playback(frames,s.assembly['cameras'],job_id=jid,episode=index)
                if self.observer:self.observer.close()
                self.observer=observer; self.observer_tick=time.monotonic()
                self.collection=False; self.replay=None; self.running=True; self.error=None
                return {'message':'Observing recorded floating-base states; live control and recording are disabled'}
            if not frames or any(f['model_sha256']!=s.digest for f in frames): raise ValueError('Rollout model mismatch')
            if self.observer:self.observer.close(); self.observer=None
            self.agent=None; s.reset(); self.replay=dict(frames=frames,index=0); self.running=True
            return {'message':'Replaying measured joint targets through physics; not live inference'}
        if op=='replay/seek':
            if not self.observer and not self.replay:
                raise ValueError('No active replay or recorded observation to seek')
            has_time='time' in p; has_index='index' in p
            if has_time==has_index:
                raise ValueError('Supply exactly one of time or index to replay/seek')
            if self.observer:
                info=self.observer.seek(p['time']) if has_time else self.observer.seek_index(p['index'])
                self.observer_tick=time.monotonic()
                if callable(getattr(self,'invalidate_preview',None)):self.invalidate_preview()
                return {'message':'Replay seek updated','replay':info}
            frames=self.replay['frames']
            if has_time:
                t_val=p['time']
                if isinstance(t_val,bool) or not isinstance(t_val,(int,float)) or not math.isfinite(t_val):
                    raise ValueError('Seek time must be a finite number')
                times=[float(f.get('sim_time',i)) for i,f in enumerate(frames)]
                idx=0
                for i,t in enumerate(times):
                    if t<=float(t_val):idx=i
                    else:break
            else:
                idx_raw=p['index']
                if isinstance(idx_raw,bool) or not isinstance(idx_raw,int):
                    raise ValueError('Seek index must be an integer')
                idx=min(len(frames)-1,max(0,idx_raw))
            self.replay['index']=idx
            return {'message':'Replay seek updated','replay':dict(mode='control-replay',index=idx,total=len(frames))}
        if op=='replay/step':
            if not self.observer and not self.replay:
                raise ValueError('No active replay or recorded observation to step')
            delta=p.get('delta',1)
            if isinstance(delta,bool) or not isinstance(delta,int):
                raise ValueError('Step delta must be an integer')
            self.running=False
            if self.observer:
                info=self.observer.step(delta)
                self.observer_tick=time.monotonic()
                if callable(getattr(self,'invalidate_preview',None)):self.invalidate_preview()
                return {'message':'Replay stepped','replay':info}
            frames=self.replay['frames']
            idx=min(len(frames)-1,max(0,int(self.replay['index'])+delta))
            self.replay['index']=idx
            return {'message':'Replay stepped','replay':dict(mode='control-replay',index=idx,total=len(frames))}
        if op=='replay/speed':
            if not self.observer:
                raise ValueError('Replay speed control requires an active recorded observation')
            info=self.observer.set_speed(p.get('speed'))
            self.observer_tick=time.monotonic()
            return {'message':'Replay speed updated','replay':info}
        if op=='shutdown': self.stop.set(); return {'message':'Stopping runtime and worker'}
        raise ValueError('Unknown operation')

    def overview_camera(self):
        owner=self.modules.view or self.observer or self.sim
        camera=owner.camera
        motion_revision=getattr(owner,'camera_motion_revision',None)
        if camera is not self.overview_owner:
            camera.appearance=getattr(self,'_overview_appearance','day')
            camera.show_grid=getattr(self,'_overview_show_grid',False)
            camera.viewport_size=getattr(self,'_overview_viewport_size',None)
            self.overview_owner=camera;self.overview_revision+=1
            self._overview_owner_token=uuid.uuid4().hex
            self._overview_follow_revision=motion_revision
        elif motion_revision is not None and motion_revision!=getattr(self,'_overview_follow_revision',None):
            self._overview_follow_revision=motion_revision;self.overview_revision+=1
        return camera

    def overview_state(self):
        camera=self.overview_camera()
        owner=self.modules.view
        follow=(owner.camera_follow_state() if callable(getattr(owner,'camera_follow_state',None)) else
                dict(follow_available=False,follow_robot=False,follow_anchor=None,follow_offset=None))
        return dict(azimuth=float(camera.azimuth),elevation=float(camera.elevation),distance=float(camera.distance),
                    lookat=np.asarray(camera.lookat,dtype=float).tolist(),appearance=camera.appearance,
                    show_grid=camera.show_grid,
                    viewport_size=list(camera.viewport_size) if camera.viewport_size else None,
                    requested_viewport_size=list(self._overview_requested_viewport_size) if getattr(self,'_overview_requested_viewport_size',None) else None,
                    revision=self.overview_revision,camera_owner=self._overview_owner_token,**follow)

    def overview_bounds(self,state):
        # Use the renderer-neutral link transforms. Bounds are for navigation,
        # not collision checks, and include a conservative accessory margin.
        transforms=state.get('world_from_links')
        if not transforms:transforms=self.sim.render_snapshot().world_from_links
        points=[]
        for name,transform in transforms.items():
            if name in ('world','floor','ground'):continue
            matrix=np.asarray(transform,dtype=float)
            if matrix.shape==(4,4) and np.isfinite(matrix).all():points.append(matrix[:3,3])
        if not points:return dict(center=[0.,0.,.85],radius=.9)
        points=np.asarray(points);center=(points.min(axis=0)+points.max(axis=0))*.5
        radius=max(.15,float(np.linalg.norm(points-center,axis=1).max())+.15)
        return dict(center=center.tolist(),radius=radius)

    def _publish_overview_image(self,image,serial):
        # Called under PreviewPump's epoch lock; never reads live physics.
        with self.lock:
            self.images['overview']=image;self._overview_image_serial=serial
            if getattr(self,'frame_ready',None):self.frame_ready.notify_all()

    def refresh_images(self,now):
        if now-getattr(self,'_display_interest',now)>2.:return
        from preview import PreviewRequest,next_display_deadline
        owner=self.modules.view or self.observer or self.sim
        renderer=owner.renderer;scene=owner.scene_description
        context=(id(owner),id(renderer),scene.model_sha256,scene.observation_profile)
        if context!=self._preview_context:
            self.invalidate_preview();self._preview_context=context
        # Both the snapshot and view detach on the physics-owning thread.
        # The worker must never call owner.render/state or touch NexusPhysics.
        stamp=(id(owner),owner.visual_revision())
        if getattr(self,'_preview_frozen_stamp',None)!=stamp:
            self._preview_frozen_snapshot=owner.render_snapshot()
            self._preview_frozen_stamp=stamp
        snapshot=self._preview_frozen_snapshot
        tick=(snapshot.sequence,snapshot.sim_time)
        if self._preview_tick is not None and (tick[0]<self._preview_tick[0] or tick[1]<self._preview_tick[1]):
            self.invalidate_preview()
        self._preview_tick=tick
        camera=self.overview_state()
        publication=getattr(self,'display_publication',None)
        if publication is not None:
            try:publication.update(scene,snapshot,stamp,camera,self.preview.epoch,now,getattr(owner,'environment',None))
            except (KeyError,TypeError,ValueError,OverflowError) as error:
                publication.disable(error)
        self.preview.navigate(camera['revision'])
        overview_stamp=(stamp,camera['revision'])
        for result in self.preview.poll():
            if result['epoch']!=self.preview.epoch:continue
            if result['error']:
                if getattr(self.preview,'publishes_overview',False):
                    failed=result.get('failed_camera')
                    with self.lock:
                        # An older failed job must not erase a newer callback.
                        if failed!='overview' or result.get('serial',0)>=getattr(self,'_overview_image_serial',0):
                            self.images.pop(failed,None)
                            if getattr(self,'frame_ready',None):self.frame_ready.notify_all()
                    self.preview_frames.pop(failed,None)
                    if failed=='overview':
                        if result.get('serial',0)>=getattr(self,'_overview_image_serial',0):
                            self.overview_stamp=None;self.next_overview_frame=now+.5
                    else:self.sensor_stamp=None;self.next_sensor_frame=now+.5
                else:
                    with self.lock:self.images.clear()
                    self.preview_frames.clear();self.overview_stamp=None;self.sensor_stamp=None
                    self.next_overview_frame=now+.5;self.next_sensor_frame=now+.5
                    continue
            images=dict(result['images']);frames=dict(result['frames'])
            if getattr(self.preview,'publishes_overview',False):
                # The render worker has already published this frame, and may
                # even have finished a newer one. Never roll its pixels back.
                images.pop('overview',None)
            previous=self.preview_frames.get('overview',{}).get('navigation_revision',-1)
            if not previous<=result['navigation_revision']<=camera['revision']:
                images.pop('overview',None);frames.pop('overview',None)
            if getattr(self,'sampling_token',None):
                for name in CAMERAS:images.pop(name,None);frames.pop(name,None)
            with self.lock:self.images.update(images)
            # Physics advances while rendering; completed older snapshots are
            # valid display frames, otherwise live previews would starve.
            self.preview_frames.update(frames)
        names=[]
        if (publication is None or now>=publication.presenting_until) and overview_stamp!=self.overview_stamp and now>=self.next_overview_frame:
            names.append('overview')
            self.overview_stamp=overview_stamp;self.next_overview_frame=next_display_deadline(self.next_overview_frame,now,1/60)
        if not getattr(self,'sampling_token',None) and stamp!=self.sensor_stamp and now>=self.next_sensor_frame:
            names.extend(scene.cameras)
            self.sensor_stamp=stamp;self.next_sensor_frame=next_display_deadline(self.next_sensor_frame,now,.1)
        if names:
            self.preview.submit(PreviewRequest(renderer,scene,copy.deepcopy(snapshot),copy.deepcopy(owner.camera),
                tuple(names),self.preview.epoch,camera['revision'],time.monotonic(),time.time()))
        self.preview_status=self.preview.status()
        self.preview_status['frames']={name:dict(value,age_seconds=max(0.,time.monotonic()-value['submitted_monotonic']))
                                      for name,value in self.preview_frames.items()}

    def invalidate_preview(self):
        if not hasattr(self,'preview'):return
        self.preview.invalidate();self.preview_frames.clear();self._preview_tick=None
        if getattr(self,'display_publication',None):self.display_publication.invalidate()
        self._preview_frozen_stamp=None;self._preview_frozen_snapshot=None
        self.overview_stamp=None;self.sensor_stamp=None;self.next_overview_frame=0.;self.next_sensor_frame=0.
        with self.lock:
            self.images.clear()
            self._overview_image_serial=0
            if getattr(self,'frame_ready',None):self.frame_ready.notify_all()
        self.preview_status=dict(self.preview.status(),frames={})

    def native_step(self):
        if not self.native_motion:return
        try:
            self.native_result.update(self.native_motion.update(.02))
        except Exception as error:
            self.sim.hold()
            self.native_result.update(phase='failed',message=str(error))
        if self.native_result['phase'] in ('completed','failed','cancelled'):
            if self.native_result['phase']=='failed':self.error=self.native_result['message']
            self.running=False;self.native_motion=None

    def begin_sampling(self,source,collection_context=None):
        from sampling import freeze_sample
        from environment_catalog import require_capture_layout
        require_capture_layout(getattr(self.sim,'environment_contract',None))
        if self.sampling_token:raise ValueError('Finish or discard the active episode first')
        self.invalidate_preview()
        task=self.store.task(self.task_id)
        from robot_profiles import UR3_HAND_E_ID,require_capture_scope
        if getattr(getattr(self.sim,'robot_model',None),'profile',None)==UR3_HAND_E_ID:
            from ur3_hand_e_release import require_task_operation
            require_capture_scope(task,self.sim.environment_contract)
            require_task_operation(task,self.sim.robot_model.operation_contract)
        self._sampling_grasp_evaluator=None
        self._sampling_hand_e_block=False
        if (task.get('workflow') or {}).get('success',{}).get('kind')=='pick-place':
            from task_workflows import UR3_BLOCK_TEMPLATE
            self._sampling_hand_e_block=task['workflow'].get('template_id')==UR3_BLOCK_TEMPLATE
            if self._sampling_hand_e_block:
                from ur3_hand_e_grasp import HandEBlockEvaluator,observation_context
            else:
                from grasp_task import GraspEvaluator,observation_context
            teacher=getattr(self,'_grasp_teacher',None)
            if (collection_context is not None and collection_context.get('generation_method') in
                    ('native-contact-pose-teacher','ur3-hand-e-native-contact-teacher') and teacher is not None):
                self._sampling_grasp_evaluator=teacher.evaluator
            else:
                observed=observation_context(self.sim,task)
                collection_context=dict(collection_context or {},**observed)
                self._sampling_grasp_evaluator=(HandEBlockEvaluator(self.sim,task,collection_context) if self._sampling_hand_e_block
                                                else GraspEvaluator(task,collection_context))
            self._sampling_grasp_evaluator.update(self.sim)
        token=uuid.uuid4().hex
        operation_id=(getattr(self,'agent',None) or {}).get('operation_id')
        if operation_id:self._capture_operations[token]=operation_id
        sample=freeze_sample(self.sim,token,self.preview.epoch)
        future=(self.sampling.begin(sample,self.task_id,source) if collection_context is None else
                self.sampling.begin(sample,self.task_id,source,collection_context=collection_context))
        self.sampling_token=token;self.sampling_future=future
        self._sampling_started=time.monotonic();self._sampling_start_sim=self.sim.time
        self._sampling_finished=None;self._sampling_final_sim=None
        self._sampling_wait_since=None;self._sampling_wait_total=0.
        self.store.active=dict(id=token,task=self.store.task(self.task_id),status='starting',frames=0)
        self.next_capture=self.sim.time+.1;self.running=True
        return future

    def observe_sampling_grasp(self):
        """Read physical quality after every owner step; never sends controls."""
        evaluator=getattr(self,'_sampling_grasp_evaluator',None)
        if self.sampling_token and evaluator is not None:
            try:return evaluator.update(self.sim)
            except Exception as error:
                self.error='Capture stopped: pick-place physical diagnostics failed: '+str(error)
                self.sampling.fail(self.error);self.running=False;self.sim.hold()
                if getattr(self,'agent',None):self.agent['phase']='failed'
                return None

    def finish_sampling(self,keep=True,success=None,*,final_reason=None):
        if not self.sampling_token:raise ValueError('No recording episode')
        terminal=None
        evaluator=getattr(self,'_sampling_grasp_evaluator',None)
        if evaluator is not None:
            try:assessment=evaluator.update(self.sim,force_score=True)
            except Exception as error:
                self.running=False;self.sim.hold()
                self.error='Capture stopped: pick-place terminal diagnostics failed: '+str(error)
                if keep:
                    self.sampling.fail(self.error)
                    raise ValueError(self.error) from error
                if getattr(self,'_sampling_hand_e_block',False):
                    assessment=dict(kind='pick-place',done=True,success=False,reason=self.error,
                        sim_time=float(self.sim.time),sim_seconds=max(0.,float(self.sim.time)-evaluator.started),
                        geometry_quality=dict(schema='dorobot.ur3-hand-e-block.geometry.v1',quality_valid=False,
                            violation_latched=bool(evaluator.geometry_violation),
                            max_observed_penetration_m=max(0.,-evaluator.minimum_signed_distance),
                            max_allowed_penetration_m=.002,measurement_error=str(error),native_samples={}))
                else:assessment=dict(kind='pick-place',done=True,success=False,reason=self.error,
                    sim_time=float(self.sim.time),sim_seconds=max(0.,float(self.sim.time)-evaluator.started),
                    geometry_quality=dict(schema='dorobot.g1-grasp-geometry.v1',quality_valid=False,
                        violation_latched=bool(evaluator.geometry_violation),
                        max_observed_penetration_m=evaluator.max_penetration,
                        max_allowed_penetration_m=evaluator.condition['max_penetration_m'],
                        measurement_error=str(error),native=dict(available=False,reason='Terminal measurement failed')))
            terminal=copy.deepcopy(dict(schema=('dorobot.ur3-hand-e-block-terminal.v1' if getattr(self,'_sampling_hand_e_block',False)
                                               else 'dorobot.g1-pick-place-terminal.v1'),sim_time=float(self.sim.time),
                sequence=int(self.sim.sequence),assessment=assessment,
                final_reason=final_reason or assessment.get('reason'),requested_success=success))
            quality=assessment.get('geometry_quality',{})
            success=bool(assessment.get('done') and assessment.get('success') is True and
                quality.get('quality_valid') is True and not quality.get('violation_latched'))
        self.running=False;self.sim.hold()
        self._set_sampling_wait(False)
        future=(self.sampling.finish(self.sampling_token,keep,success) if terminal is None else
                self.sampling.finish(self.sampling_token,keep,success,terminal_assessment=terminal))
        self.sampling_future=future
        return future

    def stop_agent_capture(self):
        """Stop the producer immediately, preserving an accepted finalization."""
        self.agent=None;self.running=False;self.sim.hold()
        if getattr(self,'sampling_token',None):
            status=self.sampling.status()
            if status['phase']=='draining' or status['token']!=self.sampling_token:
                # The writer may have completed before the owner consumed its
                # event. Never reinterpret an accepted save as a discard.
                future=getattr(self,'sampling_future',None)
                if isinstance(future,Future):return future
                return dict(message='Agent stopped; episode finalization is pending')
            return self.finish_sampling(False)
        self.close_capture_results()
        return dict(message='Agent stopped; no active episode')

    def stop_collection(self):
        """One idempotent stop transaction, completed only after owner-side drain."""
        previous=getattr(self,'_collection_stop_future',None)
        if getattr(self,'collection_stopping',False):return previous
        if not self.collection and not getattr(self,'sampling_token',None) and not self.store.active and not self.agent:
            return previous if isinstance(previous,Future) and previous.done() and previous.exception() is None else dict(message='Collection already stopped; saved episodes retained')
        future=Future();self._collection_stop_future=future;self.collection_stopping=True
        try:
            inner=self.stop_agent_capture();self.lease=None
            self._collection_stop_inner=inner if isinstance(inner,Future) else None
            self._poll_collection_stop()
        except Exception as error:
            self.collection_stopping=False;future.set_exception(error)
        return future

    def _poll_collection_stop(self):
        if not getattr(self,'collection_stopping',False):return
        future=self._collection_stop_future;inner=self._collection_stop_inner
        if inner is not None:
            if not inner.done():return
            try:inner.result()
            except Exception as error:
                self.collection_stopping=False
                if not future.done():future.set_exception(error)
                return
        if getattr(self,'sampling_token',None) or self.store.active:return
        self.close_capture_results()
        self.collection=False;self.collection_stopping=False;self.agent=None;self.running=False
        if not future.done():future.set_result(dict(message='Collection stopped after durable finalization; saved episodes retained'))

    def _set_sampling_wait(self,waiting):
        now=time.monotonic();since=getattr(self,'_sampling_wait_since',None)
        if waiting and since is None:self._sampling_wait_since=now
        elif not waiting and since is not None:
            self._sampling_wait_total=getattr(self,'_sampling_wait_total',0.)+now-since
            self._sampling_wait_since=None

    def can_advance_simulation(self,dt=.02):
        """Owner-only admission before advancing controllers AND physics time.

        A slower renderer delays wall time, never the next 0.1s sample or its
        immutable state. HTTP, completion polling and previews remain live.
        """
        if getattr(self.sim,'asset_preview',False):return False
        modules=getattr(self,'modules',None)
        module_gate=getattr(modules,'can_advance_simulation',None)
        if module_gate and not module_gate(dt):return False
        if not self.sampling_token:
            self._set_sampling_wait(False);return True
        status=self.sampling.status()
        if status['error']:
            self.error='Capture stopped: '+status['error'];self.running=False;self.sim.hold()
            if self.agent:self.agent['phase']='failed'
            self._set_sampling_wait(False);return False
        crossing=self.sim.time+dt+1e-8>=self.next_capture
        waiting=crossing and status['pending']>=status['capacity']
        self._set_sampling_wait(waiting)
        return not waiting

    def sampling_state(self):
        status=self.sampling.status();now=getattr(self,'_sampling_finished',None) or time.monotonic()
        since=getattr(self,'_sampling_wait_since',None)
        elapsed=max(0.,now-getattr(self,'_sampling_started',now)) if getattr(self,'_sampling_started',None) is not None else 0.
        sim_time=getattr(self,'_sampling_final_sim',None)
        if sim_time is None:sim_time=self.sim.time
        simulated=max(0.,sim_time-getattr(self,'_sampling_start_sim',self.sim.time))
        status.update(backpressure=since is not None,
            backpressure_wait_seconds=getattr(self,'_sampling_wait_total',0.)+(now-since if since is not None else 0.),
            wallclock_elapsed_seconds=elapsed,simulated_elapsed_seconds=simulated,
            simulation_to_wallclock_ratio=simulated/elapsed if elapsed else 0.,
            durable_samples_per_wall_second=max(0,status['durable_frames']-1)/elapsed if elapsed else 0.)
        return status

    def poll_sampling(self):
        for event in self.sampling.poll():
            if event['token']!=self.sampling_token:continue
            operation_id=getattr(self,'_capture_operations',{}).get(event['token'])
            if operation_id and event.get('begun'):
                self.capture_results.begun(operation_id,event['token'],event['active'])
            if operation_id and 'finished' in event:
                # Publish metadata only after the producer's finalized bytes
                # and result record are durable. A persistence error propagates
                # before owner token release or a successful stop ACK.
                self.capture_results.finished(operation_id,event['token'],event['finished'])
            if event.get('active') is not None or 'finished' in event:
                self.store.active=copy.deepcopy(event.get('active'))
                if 'finished' in event and getattr(self,'inventory',None):self.inventory.request_refresh()
            if event.get('error'):
                self.error='Capture stopped: '+event['error'];self.running=False;self.sim.hold()
                self._set_sampling_wait(False)
                if self.agent:self.agent['phase']='failed'
            if 'finished' in event:
                self.sampling_token=None;self.sampling_future=None;self.sensor_stamp=None
                if operation_id:self._capture_operations.pop(event['token'],None)
                self._sampling_finished=time.monotonic();self._sampling_final_sim=self.sim.time
                self._sampling_grasp_evaluator=None
            elif event.get('epoch')==self.preview.epoch and event.get('images'):
                with self.lock:self.images.update(event['images'])
                self.preview_frames.update(event['frames'])
        self.close_capture_results()
        self._poll_collection_stop()
        remaining=[]
        for outer,inner,op,token in self._deferred_replies:
            if getattr(outer,'abandoned',threading.Event()).is_set() and op=='episode/begin' and token==self.sampling_token:
                self.agent=None
                status=self.sampling.status()
                if status['token']==token and status['phase']!='draining':self.finish_sampling(False)
            if not inner.done():remaining.append((outer,inner,op,token));continue
            if not outer.done():
                try:outer.set_result(inner.result())
                except Exception as error:outer.set_exception(ValueError(str(error)))
        self._deferred_replies=remaining

    def close_capture_results(self):
        book=getattr(self,'capture_results',None)
        if book:book.close_idle((self.agent or {}).get('operation_id'),getattr(self,'sampling_token',None))

    def capture_agent_error(self,error):
        book=getattr(self,'capture_results',None)
        operation_id=(self.agent or {}).get('operation_id')
        if book and operation_id:book.failed(operation_id,error)

    def agent_step(self):
        a,s=self.agent,self.sim
        if not a:return
        grasp=(a.get('workflow') or {}).get('success',{}).get('kind')=='pick-place'
        if grasp and a['phase']=='new':
            if a.get('hand_e_block'):
                from ur3_hand_e_grasp import setup_episode,HandEBlockTeacher
            else:
                from grasp_task import setup_episode,GraspTeacher
            self.invalidate_preview();self.lease=None
            counts=a['position_successes'];minimum=min(value for value in counts if value<a['position_quota'])
            eligible={i for i,value in enumerate(counts) if value==minimum and value<a['position_quota']}
            choice=next(i for i in ((a['index']+offset)%5 for offset in range(5)) if i in eligible)
            context=setup_episode(s,self.store.task(self.task_id),seed=(a['seed']+a['index'])%(2**32),index=a['index'],position_index=choice)
            # A new seed at the same spatial preset is not an independent
            # holdout group. Keep future continuous variations of an anchor in
            # that anchor's group as well.
            if not a.get('hand_e_block'):
                context.setdefault('source_group',f'pick-place-preset-{choice}')
                context['source_group_policy']='base-preset-spatial-holdout.v1'
                context.update(generation_method='native-contact-pose-teacher',teacher=context['reference_teacher'])
            self._grasp_teacher=(HandEBlockTeacher(s,self.store.task(self.task_id),context) if a.get('hand_e_block') else
                                  GraspTeacher(s,self.store.task(self.task_id),context))
            progress=self._grasp_teacher.update()
            if a.get('hand_e_block') and not progress['done']:s.apply_action(progress['action'])
            a.update(phase='pick-place',position_index=choice,grasp=progress)
            self._agent_future=self.begin_sampling('agent/ur3-hand-e-block-contact-v1' if a.get('hand_e_block') else
                                                   'agent/contact-pick-place-v1',collection_context=context)
        if grasp and a['phase']=='pick-place':
            progress=self._grasp_teacher.update();a['grasp']=progress
            if a.get('hand_e_block') and not progress['done']:s.apply_action(progress['action'])
            if progress['done']:
                a['last_success']=progress['success'] is True
                a['last_distance_m']=progress['evaluation'].get('placement_error_xy_m' if a.get('hand_e_block') else 'distance_m')
                self._agent_future=self.finish_sampling(keep=True,success=a['last_success'],**(dict(final_reason=progress['reason']) if progress.get('reason') else {}));a['phase']='finishing'
        if a['phase']=='new':
            self.invalidate_preview();s.reset();self.lease=None
            seed=(a['seed']+a['index'])%(2**32)
            rng=np.random.default_rng(seed);origin=np.array(s.pose(a['side'])['position'])
            variation=(a.get('workflow') or {}).get('collection',{}).get('variation',{})
            target=origin+rng.uniform(variation.get('target_offset_min_m',[.04,-.025,.035]),variation.get('target_offset_max_m',[.09,.025,.10]))
            joints=s.ik(a['side'],target);s.target=dict(side=a['side'],position=target.tolist())
            context=None
            if a.get('workflow'):
                s.command(joints)
                context=dict(seed=seed,index=a['index'],task_revision=self.store.task(self.task_id).get('revision'),
                    target=target.tolist(),generation_method='closed-loop-ik',independent_demonstration=True,
                    teacher=dict(id='integral-ik-reach-v3',gain=.5,max_correction_rad=.04,correction_period_seconds=.1))
            self._agent_future=(self.begin_sampling('agent/damped-least-squares-reach-v2') if context is None else
                self.begin_sampling('agent/integral-ik-reach-v3',collection_context=context))
            s.command(joints);a['phase']='reach';a['deadline']=(a.get('workflow') or {}).get('success',{}).get('timeout_seconds',3.)
            a['within_since']=None;a['next_correction']=.4
        if a['phase']=='reach':
            distance=float(np.linalg.norm(np.array(s.pose(a['side'])['position'])-s.target['position']))
            spec=(a.get('workflow') or {}).get('success',{})
            if distance<spec.get('tolerance_m',.03):
                if a['within_since'] is None:a['within_since']=s.time
            else:a['within_since']=None
            stable=a['within_since'] is not None and s.time-a['within_since']>=spec.get('hold_seconds',0.)
            if a.get('workflow') and not stable and s.time>=a.get('next_correction',.4) and distance>=spec['tolerance_m']:
                from reach_teacher import correct_reach
                correct_reach(s,a['side'],s.target['position'])
                a['next_correction']=s.time+.1
            complete=(bool(a.get('workflow')) and stable and s.time>=.1) or s.time>=a['deadline']
            if complete:
                success=stable if a.get('workflow') else distance<.03
                a['last_success']=success;a['last_distance_m']=distance
                self._agent_future=self.finish_sampling(keep=True if a.get('workflow') else success,success=success);a['phase']='finishing'
        if a['phase']=='finishing' and self._agent_future.done():
            finalized=self._agent_future.result()
            # The future can complete just after poll_sampling drained events.
            # Do not reset physics or start another episode until its event has
            # released the owner's mirror of the previous recording token.
            if self.sampling_token is not None:return
            if a.get('workflow'):
                a['last_success']=bool(finalized.get('status')=='saved' and finalized.get('success') is True)
                a['successes']+=int(a['last_success']);a['failures']+=int(not a['last_success'])
                if grasp and a['last_success']:a['position_successes'][a['position_index']]+=1
                if a['last_success']:a['remaining']-=1
            else:a['remaining']-=1
            a['index']+=1
            if a.get('stop_on_failure') and not (finalized.get('status')=='saved' and finalized.get('success') is True):
                self.last_agent_result=copy.deepcopy(dict(a,status='stopped-on-failure',episode_id=finalized.get('id')))
                self.agent=None;self.running=False
                self.error='Collection stopped after a finalized failed episode; inspect the saved outcome before continuing'
                return
            if a.get('max_attempts') and a['index']>=a['max_attempts'] and a['remaining']>0:
                self.error='Collection attempt budget reached; review failed demonstrations and target ranges before continuing'
                self.agent=None;self.running=False;return
            if a['remaining']<=0:self.agent=None;self.running=False
            else:a['phase']='new';self.running=True

    @staticmethod
    def environment_summary(owner):
        document=getattr(owner,'environment',None)
        if not document:return None
        return dict(id=document['id'],title=copy.deepcopy(document['title']),
            stations=copy.deepcopy(document['stations']),bounds=copy.deepcopy(document['bounds']))

    def publish(self):
        self.close_capture_results()
        publish_started=time.perf_counter()
        stage_started=publish_started;stages={}
        def mark(name):
            nonlocal stage_started
            now=time.perf_counter();stages[name]=1000*(now-stage_started);stage_started=now
        from native_actions import catalogue
        owner=self.modules.view or self.observer or self.sim
        state=owner.state()
        mark('robot_state')
        state.update(self.identity)
        state['startup']=copy.deepcopy(getattr(self,'startup',None))
        state['preview']=copy.deepcopy(getattr(self,'preview_status',{}))
        state['sampling']=self.sampling_state() if getattr(self,'sampling',None) else None
        state['control_revision']=getattr(self,'control_revision',0)
        state['collection_capabilities']=dict(stop_on_failure=True,durable_capture_results=True)
        state['last_agent_result']=copy.deepcopy(getattr(self,'last_agent_result',None))
        if getattr(self,'scenes',None):state.update(self.scenes.state())
        environment=self.environment_summary(owner)
        if environment is not None:state['environment']=environment
        if getattr(self,'orchestration',None):state['orchestration']=self.orchestration.state()
        state.update(overview_view=self.overview_state(),overview_bounds=self.overview_bounds(state))
        mark('live_status')
        inventory=self.inventory.get_snapshot() if getattr(self,'inventory',None) else None
        if inventory is not None:
            tasks,episodes,jobs=inventory.tasks,inventory.episodes,inventory.jobs
            issues=getattr(inventory,'issues',())
            state['metadata_inventory']=dict(ready=inventory.ready,revision=inventory.revision,error=inventory.error,updated_at=inventory.updated_at,
                partial=bool(issues or inventory.error),issues=issues)
        else:
            from environment_catalog import normalize_environment_contract
            tasks=[dict(task,environment_contract=normalize_environment_contract(task.get('environment_contract'))) for task in self.store.tasks()]
            episodes,jobs=self.store.episodes(),self.jobs.list()
        state.update(project_root=str(ROOT),phase='running' if self.running else 'paused',collection=self.collection,collection_stopping=getattr(self,'collection_stopping',False),task_id=self.task_id,
                     episode=copy.deepcopy(self.store.active),agent=copy.deepcopy(self.agent),tasks=tasks,episodes=episodes,jobs=jobs,
                     controller=self.lease['source'] if self.lease else None,policy=self.policy.state() if self.policy else None,
                     replay=self.observer.info() if self.observer else (dict(mode='control-replay',index=self.replay['index'],total=len(self.replay['frames'])) if self.replay else None),
                     error=self.error,backend='Recorded states / Nexus renderer' if self.observer else 'Dimforge Nexus / native Python')
        from business_workspaces import workspace_info
        state['workspace']=workspace_info(getattr(self,'workspace','manipulation'))
        if getattr(self.sim,'asset_preview',False) and not self.modules.view and not self.observer:
            state.update(backend='Asset preview / Nexus renderer; physics starts after model loading',state_origin='asset-preview')
        mark('inventory')
        if getattr(self,'workflows',None):state['workflow']=self.workflows.snapshot(tasks,episodes)
        mark('workflow')
        # Published phases and measured poses must refer to the same tick.
        # Controllers mutate their live result dictionaries between publications.
        cached_modules=getattr(inventory,'modules',None)
        state.update(modules=cached_modules if cached_modules is not None else ([] if inventory is not None else self.modules.registry.list()),module_session=self.modules.state(),
                     module_operation=dict(self.modules.operation) if self.modules.operation else None,
                     native_operations=catalogue(self),native_operation=dict(self.native_result) if self.native_result else None)
        if getattr(self,'operators',None):
            state.update(operators=self.operators.list(),operator_session=self.operators.state(),operator_operation=self.operators.operation())
            if (state['operator_session'] or {}).get('control_owned'):
                for item in state['native_operations']:
                    item.update(available=False,reason='External operator execution is active or its cancellation is unconfirmed')
        mark('capabilities')
        state['runtime_timing']=dict(previous_publish_ms=getattr(self,'_publish_ms',0.),
                                    previous_stages_ms=getattr(self,'_publish_stages',{}))
        state['preview_transport']=dict(overview_rgb=1,overview_wait_ms=250)
        publication=getattr(self,'display_publication',None)
        if self.identity.get('platform') in ('win32','darwin') and publication is not None and publication.identity:
            state['preview_transport']['gpu_identity']=publication.identity
        if publication is not None:
            state['preview_transport']['active_overview']='shared-gpu' if time.perf_counter()<publication.presenting_until else 'runtime-rgb'
            if publication.failure:state['preview_transport']['display_error']=publication.failure
        # Encode one immutable published snapshot rather than repeating the
        # full history serialization for each independent polling UI client.
        wire=encode_published_state(state,inventory)
        mark('encode')
        with self.lock:
            self.snapshot=state;self.snapshot_wire=wire
            self.snapshot_revision=getattr(self,'snapshot_revision',0)+1
            self.snapshot_etag=f'"state-{self.identity.get("pid",os.getpid())}-{getattr(self,"workspace","manipulation")}-{self.snapshot_revision}"'
        self._publish_ms=1000*(time.perf_counter()-publish_started)
        self._publish_stages=stages

    def capture_operator_inputs(self,sources):
        """Take one owner-thread snapshot; the HTTP worker receives values only."""
        owner=self.modules.view or self.observer or self.sim
        state=owner.state();stamp=time.time();inputs=[]
        for source in sources:
            if source['kind']=='robot_state':
                payload={key:state.get(key) for key in ('model_sha256','sim_time','sequence','base_mode','joint_names','joint_positions','end_effectors','world_from_links') if state.get(key) is not None}
            elif source['kind']=='camera_rgb':
                frame=owner.render(source['camera'])
                payload=dict(mime='image/png',width=int(frame.shape[1]),height=int(frame.shape[0]),base64=base64.b64encode(png(frame)).decode('ascii'),model_sha256=state.get('model_sha256'))
            else:raise ValueError('Unknown registered operator input source')
            inputs.append(dict(source=dict(source),captured_at=stamp,sim_time=state.get('sim_time'),sequence=state.get('sequence'),payload=payload))
        return inputs

    def grant_operator_control(self,entry,run_id):return self.operator_control.grant(entry,run_id)

    def revoke_operator_control(self,run_id):self.operator_control.revoke(run_id)

    def drain_commands(self,limit=20):
        for _ in range(limit):
            try:op,p,f=self.queue.get_nowait()
            except queue.Empty:break
            if not f.set_running_or_notify_cancel():continue
            try:
                result=self.command(op,p)
                if isinstance(result,Future):self._deferred_replies.append((f,result,op,self.sampling_token))
                else:f.set_result(result)
            except Exception as error:f.set_exception(ValueError(str(error)))

    def run(self):
        started=time.monotonic()
        role=getattr(self,'workspace','manipulation')
        initial=getattr(self,'initial_selection',None) or {}
        try:
            if self.stop.is_set():return
            options={'robot_profile_id':self.scenes.initial_robot_profile_id} if role=='manipulation' and getattr(self,'scenes',None) else {}
            if 'observation_profile' in initial:options['observation_profile']=initial['observation_profile']
            self.sim=self.create_scene(self.scenes.initial,**options) if getattr(self,'scenes',None) else Simulation()
            self.startup=dict(phase='preparing',seconds=time.monotonic()-started)
            with self.lock:self.snapshot=dict(self.identity,phase='preparing',startup=dict(self.startup))
            print('G1 startup: preparing native physics kernels',flush=True)
            preparation=self.sim.prepare()
            if self.stop.is_set():return
            self.startup=dict(phase='ready',seconds=time.monotonic()-started,physics=preparation)
            print(f'G1 startup: ready in {self.startup["seconds"]:.3f}s (physics preparation {preparation["seconds"]:.3f}s)',flush=True)
            from robot_contracts import simulation_contract
            robot=simulation_contract(self.sim) if role=='manipulation' and getattr(self,'scenes',None) else None
            if initial:
                from environment_catalog import environment_contract
                if self.sim.environment_contract!=environment_contract(self.scenes.initial):raise ValueError('Loaded scene differs from the requested scene')
                if robot is not None and robot['profile_id']!=initial['robot_profile_id']:raise ValueError('Loaded robot differs from the requested robot')
                if 'observation_profile' in initial and self.sim.scene_description.observation_profile!=initial['observation_profile']:
                    raise ValueError('Loaded sensors differ from the requested observation profile')
            self.running=False; self.collection=False; self.task_id=self.scenes.task(self.sim.environment,
                getattr(getattr(self.sim,'scene_description',None),'observation_profile',None),
                robot) if getattr(self,'scenes',None) else DEFAULT_TASK
            if getattr(self,'inventory',None):
                self.inventory.request_refresh()
            self.agent=None; self.replay=None; self.observer=None; self.policy=None; self.lease=None; self.sequences={}; self.next_capture=0
            self.native_motion=None;self.native_result=None
            self.overview_owner=None;self.overview_revision=0
            self.overview_stamp=None;self.sensor_stamp=None;self.next_overview_frame=0.;self.next_sensor_frame=0.
            if initial:
                self.scenes.operation.update(phase='completed',finished=time.time(),environment_contract=dict(self.sim.environment_contract),preparation=preparation)
            self.publish()
            if initial:
                preference={'id':initial['id']}
                if robot is not None:preference['robot_profile_id']=robot['profile_id']
                try:atomic_json(self.scenes.preference,preference)
                except OSError as error:self.scenes.operation['preference_error']=str(error)
            self.ready.set(); deadline=time.perf_counter(); next_publish=0.
            while not self.stop.is_set():
                self.poll_sampling()
                if self.agent and self.agent['phase']=='finishing':
                    try:self.agent_step()
                    except Exception as error:
                        self.capture_agent_error(error)
                        self.error='Agent stopped: '+str(error);self.agent=None;self.running=False
                self.drain_commands()
                if not self.stop.is_set() and getattr(self,'scenes',None) and self.scenes.poll():
                    deadline=time.perf_counter();next_publish=0.
                    # Scene preparation blocks this owner thread. Honor all
                    # requests already queued during that transaction, in FIFO
                    # order, before a pending workflow starts file preparation.
                    self.drain_commands(self.queue.qsize())
                now=time.monotonic()
                display_now=time.perf_counter()
                self.operator_control.poll()
                self.operators.poll()
                self.modules.poll()
                self.jobs.poll()
                if getattr(self,'workflows',None):self.workflows.poll()
                if self.modules.view:
                    self.refresh_images(display_now)
                    if display_now>=next_publish:
                        next_publish=display_now+.1;self.publish()
                    deadline+=1/120
                    if deadline<time.perf_counter():deadline=time.perf_counter()
                    wait_tick(self.stop,deadline);continue
                if self.observer:
                    # Recorded observation follows its timestamps even when the
                    # display is slower. Live physics below never skips steps.
                    elapsed=max(0.,now-self.observer_tick); self.observer_tick=now
                    if self.running and self.observer.advance(elapsed):self.running=False
                    self.refresh_images(display_now)
                    if display_now>=next_publish:
                        next_publish=display_now+.1; self.publish()
                    deadline+=1/120
                    if deadline<time.perf_counter():deadline=time.perf_counter()
                    wait_tick(self.stop,deadline)
                    continue
                if self.policy:
                    action=self.policy.poll()
                    policy_controls=self._policy_controls_simulation()
                    if action is not None and self.running and policy_controls:
                        try:
                            if self.policy.kind=='vla':
                                from policy_actions import project_policy_action
                                projected=project_policy_action(action,robot_model=self.sim.robot_model);self.sim.apply_action(projected['action'])
                                self.policy.last_projection=projected['projection']
                            else:
                                ids=self.sim.action_ids[:7]; ranges=self.sim.ranges[ids]
                                targets=np.clip(self.sim.physics.commanded[ids]+np.clip(action,-1,1)*.04,ranges[:,0],ranges[:,1])
                                self.sim.command(dict(zip([self.sim.names[i] for i in ids],targets.tolist())))
                        except ValueError as error: self.error='Policy command rejected: '+str(error); self.running=False
                    if self.running and policy_controls and self.policy.status=='ready' and not self.policy.pending and self.sim.sequence%5==0:
                        if self.policy.kind=='vla':
                            value=dict(state=self.sim.observation().tolist(),images=[self.sim.render(n) for n in CAMERAS],instruction=self.policy_instruction,sequence=self.sim.sequence,
                                physics_contract=self.sim.state()['physics_contract'],observation_profile=self.sim.state()['observation_profile'],
                                environment_contract=self.sim.state().get('environment_contract'),robot_contract=self.sim.state().get('robot_contract'),
                                sensor_sampling_contract=self.sim.state().get('sensor_sampling_contract'))
                        else:
                            sim=self.sim; names=[sim.names[i] for i in sim.action_ids[:7]]
                            vel=[sim.physics.velocities[sim.names.index(n)] for n in names]
                            pose=np.array(sim.pose('left')['position']); target=np.array(sim.target['position'])
                            value=dict(observation=[*sim.observation()[:7].tolist(),*vel,*pose,*target,*(target-pose)],sequence=sim.sequence,
                                physics_contract=sim.state()['physics_contract'],observation_profile=sim.state()['observation_profile'],
                                environment_contract=sim.state().get('environment_contract'))
                        self.policy.submit(value)
                    if policy_controls and self.policy.status=='failed': self.running=False
                if self.lease and now>self.lease['until']:
                    # Deadman: hold measured pose. Do not keep pursuing a stale target.
                    self.sim.hold()
                    self.lease=None
                if self.running and self.can_advance_simulation():
                    self.native_step()
                    try:self.agent_step()
                    except (ValueError,RuntimeError) as error:
                        self.capture_agent_error(error)
                        if self.sampling_token:self.finish_sampling(False)
                        self.agent=None; self.running=False; self.error='Agent stopped: '+str(error)
                    if self.replay and self.sim.sequence%5==0:
                        r=self.replay
                        if r['index']>=len(r['frames']): self.replay=None; self.running=False
                        else:
                            frame=r['frames'][r['index']]; self.sim.command(dict(zip(frame['joint_names'],frame['commanded_positions'])))
                            self.sim.target=frame.get('target'); r['index']+=1
                    if self.running:
                        module_period=getattr(self.modules,'step_seconds',None)
                        rates=(self.agent.get('grasp') or {}).get('action_rates') if self.agent and self.agent.get('hand_e_block') else None
                        self.sim.step(module_period() if module_period else .02,**({'action_rates':rates} if rates else {}))
                        self.observe_sampling_grasp()
                    if self.running and self.sampling_token and self.sim.time+1e-8>=self.next_capture:
                        from sampling import freeze_sample
                        try:
                            if self.agent and (self.agent.get('workflow') or {}).get('success',{}).get('kind')=='pick-place':
                                self.agent['grasp']=self._grasp_teacher.update()
                            self.sampling.submit(freeze_sample(self.sim,self.sampling_token,self.preview.epoch));self.next_capture+=.1
                        except Exception as error:
                            self.sampling.fail(str(error))
                            self.error='Capture stopped: '+str(error);self.running=False;self.sim.hold()
                            if self.agent:self.agent['phase']='failed'
                self.refresh_images(display_now)
                if display_now>=next_publish:
                    next_publish=display_now+.1; self.publish()
                deadline+=.02 if self.running else 1/120
                if deadline<time.perf_counter(): deadline=time.perf_counter() # Never rush a backlog of motions.
                wait_tick(self.stop,deadline)
        except Exception as error:
            self.error=str(error); traceback.print_exc(); self.ready.set()
            from robot_profiles import resource_issue
            scenes=getattr(self,'scenes',None)
            robot=getattr(scenes,'initial_robot_profile_id',None) if role=='manipulation' else None
            self.startup=dict(phase='failed',seconds=time.monotonic()-started,error=self.error,
                error_detail=resource_issue(error,robot if robot and isinstance(error,PermissionError) else role),requested_robot_profile_id=robot,
                requested_environment_id=getattr(scenes,'initial',{}).get('id'))
            with self.lock:self.snapshot=dict(self.identity,phase='failed',error=self.error,startup=dict(self.startup),scene_operation=getattr(scenes,'operation',None));self.snapshot_wire=None
        finally:
            self.stop.set()
            with self.lock:
                commands=getattr(self,'queue',None)
                while commands is not None:
                    try:_,_,waiting=commands.get_nowait()
                    except queue.Empty:break
                    if not waiting.done():waiting.set_exception(ValueError('Runtime stopped before command execution'))
            for outer,_,_,_ in getattr(self,'_deferred_replies',[]):
                if not outer.done():outer.set_exception(RuntimeError('Runtime stopped before operation acknowledgement'))
            with self.lock:self.images.clear()
            self.cleanup_errors=[]
            for name in ('workflows','inventory','preview','sampling','operators','orchestration','jobs','modules','policy','observer','sim'):
                resource=getattr(self,name,None)
                if resource is None:continue
                try:
                    if resource.close() is False:raise RuntimeError('Cleanup deadline exceeded')
                except Exception as error:self.cleanup_errors.append(f'{name}: {error}')
            if self.cleanup_errors:
                print('G1 workspace cleanup: '+' | '.join(self.cleanup_errors),flush=True)

    def create_scene(self,document,*,observation_profile=None,robot_profile_id=None,
                     operation_contract=None,prepared_directory=None):
        if getattr(self,'workspace','manipulation') in ('rl','showcase'):
            if operation_contract is not None or prepared_directory is not None:raise ValueError('Hand-E operations belong to Manipulation')
            if observation_profile is not None:raise ValueError('VLA observation profiles belong to Manipulation')
            from workspace_preview import WorkspacePreview
            return WorkspacePreview(self.workspace,document)
        from robot_contracts import model_for_profile
        from robot_profiles import G1_ID,UR3_HAND_E_ID
        selected=robot_profile_id or getattr(getattr(getattr(self,'sim',None),'robot_model',None),'profile',G1_ID)
        if selected==UR3_HAND_E_ID:
            from scene_profiles import DEFAULT_SENSOR_PROFILE
            if observation_profile not in (None,DEFAULT_SENSOR_PROFILE):raise ValueError('Hand-E requires calibrated RGB-D v2')
            if prepared_directory is not None:
                from ur3_hand_e_factory import model_for_operation
                model=model_for_operation(operation_contract,prepared_directory=prepared_directory,environment=document,
                    observation_profile=observation_profile if observation_profile is not None else DEFAULT_SENSOR_PROFILE)
            else:model=model_for_profile(selected,environment=document,operation_contract=operation_contract)
        else:
            if operation_contract is not None or prepared_directory is not None:raise ValueError('Explicit Hand-E operations require the Hand-E robot profile')
            model=model_for_profile(selected)
        return Simulation(environment=document,robot_model=model,**({'observation_profile':observation_profile} if observation_profile is not None else {}))


def http_handler(runtime_provider):
    """Length-delimited HTTP/1.1; each connection has a bounded idle lifetime."""
    class Handler(BaseHTTPRequestHandler):
        protocol_version='HTTP/1.1'
        def setup(self):
            super().setup();self.connection.settimeout(30)
            # Interactive loopback responses write headers and bodies separately.
            # Disable Nagle on the sending side too: otherwise a small camera
            # acknowledgement can wait for the peer's delayed ACK.
            self.connection.setsockopt(socket.IPPROTO_TCP,socket.TCP_NODELAY,1)
        def handle(self):
            try:super().handle()
            except (ConnectionError,TimeoutError):
                # A closed native polling client is not a runtime failure.
                self.close_connection=True
        def log_message(self,fmt,*args):
            if not self.path.endswith('/state') and '/frame/' not in self.path and '/display/' not in self.path: super().log_message(fmt,*args)
        def send(self,obj,status=200,mime='application/json',headers=None):
            data=obj if isinstance(obj,bytes) else json.dumps(obj,allow_nan=False,ensure_ascii=False).encode()
            try:
                self.send_response(status); self.send_header('Content-Type',mime)
                if status!=304:self.send_header('Content-Length',str(len(data)))
                for key,value in (headers or {}).items():self.send_header(key,value)
                self.send_header('Cache-Control','no-store')
                if self.close_connection:self.send_header('Connection','close')
                self.end_headers();self.wfile.write(data)
            except (BrokenPipeError,ConnectionResetError,TimeoutError,OSError):self.close_connection=True
        def reject(self,obj,status):
            self.close_connection=True
            self.send(obj,status)
            # RFC 9112 section 9.6: half-close after the response, then discard
            # pending input before closing. Do not interpret invalid framing or
            # turn its bytes into another request. Both time and size are bounded.
            previous=self.connection.gettimeout();deadline=time.monotonic()+.1;remaining=65536
            try:
                self.wfile.flush();self.connection.shutdown(socket.SHUT_WR)
                while remaining>0:
                    wait=deadline-time.monotonic()
                    if wait<=0:break
                    self.connection.settimeout(wait)
                    data=self.rfile.read1(min(remaining,4096))
                    if not data:break
                    remaining-=len(data)
            except (OSError,TimeoutError):pass
            finally:self.connection.settimeout(previous)
        def do_GET(self):
            runtime=runtime_provider()
            self._body_attempted=False
            # GET bodies are unsupported. Close rather than interpret their bytes
            # as the following request on a persistent stream.
            if self.headers.get('Transfer-Encoding') or self.headers.get('Content-Length','0')!='0':
                self.reject({'error':'GET request bodies are unsupported'},400);return
            path=urlparse(self.path).path
            try:
                from business_workspaces import route_path,WorkspaceConflict
                runtime,path=route_path(path,runtime)
            except WorkspaceConflict as error:self.send({'error':str(error)},409);return
            except ValueError as error:self.send({'error':str(error)},404);return
            if path=='/api/health' and hasattr(runtime,'health'):
                self.send(runtime.health())
            elif path=='/api/state':
                with runtime.lock:
                    value=getattr(runtime,'snapshot_wire',None) or runtime.snapshot
                    etag=getattr(runtime,'snapshot_etag',None)
                if etag and self.headers.get('If-None-Match')==etag:
                    self.send(b'',304,'application/json',{'ETag':etag});return
                self.send(value,headers={'ETag':etag} if etag else None)
            elif path in ('/api/display/scene','/api/display/pose'):
                publication=getattr(runtime,'display_publication',None)
                if publication is None:self.send(b'',404);return
                try:since=int(self.headers.get('X-Nexus-Serial','0'))
                except ValueError:self.send(b'',400);return
                runtime._display_interest=time.perf_counter()
                data,status=publication.read(path.rsplit('/',1)[1],self.headers.get('X-Nexus-Owner'),
                    self.headers.get('X-Nexus-Epoch'),since,self.headers.get('X-Nexus-Presenting')=='1')
                self.send(data,status,'application/octet-stream')
            elif path.startswith('/api/frame/'):
                runtime._display_interest=time.perf_counter()
                name=path.rsplit('/',1)[1]
                from display_frame import OverviewFrame
                raw=name=='overview-rgb'
                try:wait_ms=int(self.headers.get('X-G1-Wait-Ms','0')) if raw else 0
                except ValueError:self.send({'error':'Invalid frame wait'},400);return
                if not 0<=wait_ms<=250:self.send({'error':'Frame wait must be 0..250ms'},400);return
                deadline=time.monotonic()+wait_ms/1000
                condition=getattr(runtime,'frame_ready',None)
                with runtime.lock:
                    while True:
                        value=runtime.images.get('overview' if raw else name)
                        tag=value.etag if raw and isinstance(value,OverviewFrame) else None
                        remaining=deadline-time.monotonic()
                        if (not condition or not tag or tag!=self.headers.get('If-None-Match') or remaining<=0
                                or getattr(runtime,'stop',None) and runtime.stop.is_set()):break
                        condition.wait(remaining)
                etag=value.etag if raw and isinstance(value,OverviewFrame) else None
                if etag and self.headers.get('If-None-Match')==etag:
                    self.send(b'',304,'application/octet-stream',{'ETag':etag});return
                if isinstance(value,OverviewFrame):
                    value=value.raw if raw else value.png()
                elif raw:value=None
                trace=raw and value and os.environ.get('G1_TRACE_FRAME_UPLOAD')=='1'
                sent_at=time.time()*1000 if trace else None
                self.send(value if value else {'error':'Frame not ready'},200 if value else 404,
                          ('application/octet-stream' if raw else 'image/png') if value else 'application/json',
                          {'ETag':etag} if etag else None)
                if trace:print('G1_PREVIEW_SENT '+json.dumps(dict(epoch_ms=time.time()*1000,started_epoch_ms=sent_at,etag=etag)),flush=True)
            else: self.send({'error':'Not found'},404)
        def do_POST(self):
            from business_workspaces import RuntimeSessions,WorkspaceConflict
            runtime=runtime_provider();port=self.server.server_address[1]
            self._body_attempted=False
            # No cross-origin web control of a loopback robot runtime.
            if self.headers.get('Origin') or self.headers.get('Host') not in (f'127.0.0.1:{port}',f'localhost:{port}'):
                self.reject({'error':'Loopback native clients only'},403); return
            try:
                if self.headers.get('Transfer-Encoding') or len(self.headers.get_all('Content-Length',[]))!=1:
                    raise ValueError('Supply one Content-Length; transfer encodings are unsupported')
                length=int(self.headers.get('Content-Length','0'))
                if not 0<length<=65536: raise ValueError('JSON body must be 1..65536 bytes')
                if self.headers.get('Content-Type','').split(';')[0]!='application/json': raise ValueError('Expected application/json')
                self._body_attempted=True
                body=self.rfile.read(length)
                if len(body)!=length:raise ValueError('Truncated JSON body')
                from business_workspaces import route_path
                runtime,path=route_path(urlparse(self.path).path,runtime)
                payload=json.loads(body); op=path.removeprefix('/api/')
                if not isinstance(payload,dict): raise ValueError('Expected JSON object')
                if op=='shutdown' and isinstance(runtime,RuntimeSessions):
                    runtime.stop.set();self.send({'message':'Stopping runtime and workers'})
                elif isinstance(runtime,RuntimeSessions):self.send({'error':'Unknown service operation'},404)
                else:self.send(runtime.request(op,payload))
            except WorkspaceConflict as error:self.reject({'error':str(error)},409)
            except (ValueError,KeyError,TypeError,UnicodeError) as error:
                # In validation failures the body may not have been consumed.
                self.reject({'error':str(error)},400)
            except (TimeoutError,ConnectionError,OSError) as error:
                self.close_connection=True;self.send({'error':str(error)},503)
    return Handler


def serve(port, root):
    sessions=None
    server=ThreadingHTTPServer(('127.0.0.1',port),http_handler(lambda:sessions)); server.timeout=.2
    try:
        # Bind first: a busy/refused port must not leave a physics thread alive.
        from business_workspaces import RuntimeSessions
        sessions=RuntimeSessions(root,port)
        print(f'G1 runtime http://127.0.0.1:{port} | data: {root}',flush=True)
        while not sessions.stop.is_set(): server.handle_request()
    finally:
        try:
            if sessions is not None:sessions.close()
        finally:server.server_close()


def main():
    parser=argparse.ArgumentParser(); parser.add_argument('--port',type=int,default=4781); parser.add_argument('--data',type=Path,default=ROOT/'workbench-data')
    args=parser.parse_args(); serve(args.port,args.data.resolve())


if __name__=='__main__': main()
