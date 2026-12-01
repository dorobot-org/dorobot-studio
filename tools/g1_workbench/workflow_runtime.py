from native_ppo_profiles import PPO_RUNNERS,binding
"""Business workflows composed from the existing capture, jobs and model runners."""
import copy
import hashlib
import json
from pathlib import Path
import time
from batch_jobs import BatchQueue
from data_browser import EpisodeBrowser
from dataset import atomic_json,identifier
from environment_catalog import normalize_environment_contract


READ_ONLY_CONTROL=frozenset(('agent/result','workflow/data/preview','workflow/episode/review',
    'workflow/episode/review_batch','workflow/batch/create','workflow/batch/control',
    'workflow/dataset/release','workflow/dataset/export','workflow/model/export','workflow/task/save','workflow/task/duplicate','workflow/task/archive'))


def templates(*,straight_promotion=None,stand_promotion=None):
    from task_workflows import catalogue,UR3_BLOCK_TEMPLATE
    result=catalogue()
    for item in result:
        side=item['workflow']['success'].get('side')
        item['instruction']=(f'Pick up the wooden cube with the {side} Hand-E and place it on the blue marker.'
                             if item['id']==UR3_BLOCK_TEMPLATE else
                             f'Pick up the red block with the {side} gripper and place it on the blue target.'
                             if item['workflow']['success']['kind']=='pick-place' else
                             f'Move the {side} gripper to the target.' if side else
                             'Complete the demonstrated task using both arms.')
    from locomotion_templates import task_templates
    result.extend(task_templates(straight_promotion=straight_promotion,stand_promotion=stand_promotion))
    result.append(dict(id='rl-motion-reference',family='rl',title='Motion imitation',label_zh='参考动作模仿',
        label_en='Motion imitation',available=False,reason='Requires a validated 3D reference and a tracking training adapter; 2D animation alone is not a dynamics policy',verified_skill=False,config={}))
    return result


def _integer(value,name,low,high):
    if type(value) is not int or not low<=value<=high:raise ValueError(f'{name} must be an integer in {low}..{high}')
    return value


def simulation_observation_profile(sim):
    from scene_profiles import observation_contract,normalize_observation_contract
    profile=getattr(getattr(sim,'scene_description',None),'observation_profile',None)
    return observation_contract(profile) if isinstance(profile,str) else normalize_observation_contract(profile)


class Workflows:
    def __init__(self,runtime):
        self.runtime=runtime;self.root=runtime.root
        self.batches=BatchQueue(self.root/'batches',runtime.jobs,self.root,recover=getattr(runtime,'workspace',None)!='showcase')
        self.browser=EpisodeBrowser(self.root)
        self.selected_model=None;self.error=None;self.pending_model=None;self.operation=None
        self._batch_summary_jobs=None;self.pending_setup=None
        self._operation_module=None

    def begin_operation(self,value):
        # Module operations replace their dictionary when a new request starts,
        # then update it in place. Capture that request boundary, not wall time:
        # an older setup must not hide a later module load/import or its failure.
        self.operation=value
        self._operation_module=getattr(getattr(self.runtime,'modules',None),'operation',None)

    def current_operation(self):
        module=getattr(getattr(self.runtime,'modules',None),'operation',None)
        if self.operation is None:return module
        return module if module is not None and module is not self._operation_module else self.operation

    def resources(self):
        inventory=getattr(self.runtime,'inventory',None)
        snapshot=inventory.get_snapshot() if inventory else None
        return getattr(snapshot,'workflow',None) or {}

    def model(self,model_id):
        model=next((item for item in self.resources().get('models',[]) if item['id']==model_id),None)
        if model is None:raise ValueError('Select a model from the current model inventory')
        if model.get('status')!='available':raise ValueError(model.get('reason') or 'Model is unavailable')
        # Published inventory arrays are tuples, including ordered robot actions.
        # Detach only the selected command input; keep the published tree frozen.
        from metadata_inventory import thaw
        return thaw(model)

    def snapshot(self,tasks,episodes):
        from task_workflows import resolve_workflow
        inventory=getattr(self.runtime,'inventory',None)
        snapshot=inventory.get_snapshot() if inventory is not None else None
        resources=(getattr(snapshot,'workflow',None) or {}) if inventory is not None else self.resources()
        reviews=resources.get('reviews',[])
        reviewed={item['episode_id']:item for item in reviews if item.get('episode_id') and item.get('status')!='unavailable'}
        specs=[]
        for task in tasks:
            entry=dict(task)
            if task.get('status')=='unavailable':
                specs.append(dict(entry,workflow=None,episode_count=None,accepted_count=None));continue
            try:entry['workflow']=resolve_workflow(task)
            except ValueError as error:entry.update(workflow=None,error=str(error))
            listed=[episode for episode in episodes if episode.get('status')!='unavailable' and episode['task']['id']==task['id']]
            entry.update(episode_count=len(listed),accepted_count=sum(reviewed.get(episode['id'],{}).get('decision')=='accepted' for episode in listed))
            specs.append(entry)
        batch_state=self.batches.snapshot()
        for batch in batch_state['batches']:
            entry=next(iter(batch['entries']),{})
            if batch.get('status')!='unavailable':batch['family']='rl' if entry.get('kind','').startswith('locomotion_') else 'vla'
            batch['task_id']=entry.get('source',{}).get('task_id') or entry.get('config',{}).get('task_id')
        models=[];environment=normalize_environment_contract(getattr(self.runtime.sim,'environment_contract',None))
        for item in resources.get('models',[]):
            model=dict(item)
            if model.get('status')=='available':
                try:
                    robot_reason=''
                    compatible=normalize_environment_contract(model.get('environment_contract'))==environment
                    runner=model.get('runner') or ('smolvla' if model.get('family')=='vla' else 'g1-locomotion')
                    if runner=='smolvla':
                        from scene_profiles import normalize_observation_contract
                        from robot_contracts import profile_id
                        from robot_profiles import G1_ID,profile_definition
                        definition=profile_definition(profile_id(model))
                        if not definition['available']:robot_reason=definition.get('reason_en') or definition['reason']
                        selected=getattr(getattr(self.runtime.sim,'robot_model',None),'profile',G1_ID)
                        compatible=compatible and profile_id(model)==selected
                        if model.get('model_sha256') is not None:compatible=compatible and model['model_sha256']==getattr(self.runtime.sim,'digest',None)
                        compatible=(normalize_observation_contract(model.get('observation_profile'))==simulation_observation_profile(self.runtime.sim)) and compatible
                    model.update(compatible=compatible and not robot_reason,reason=robot_reason or ('' if compatible else ('Loading will prepare the model\'s pinned scene and observation profile with its frozen robot configuration' if runner=='smolvla' else 'Loading will prepare the model\'s pinned scene')))
                except ValueError as error:model.update(compatible=False,reason=str(error))
            models.append(model)
        pending=dict(status='metadataPending',available=False,reason='Waiting for installed native migration metadata',receipt_sha256=None)
        choices=templates(straight_promotion=resources.get('straight_promotion',pending),
            stand_promotion=resources.get('stand_promotion',pending));role=getattr(self.runtime,'workspace',None)
        if role=='rl':choices=[item for item in choices if item['id'] in ('rl-zealot-reference','rl-zealot-walk23','rl-zealot-straight23','rl-zealot-stand23','rl-motion-reference')]
        elif role=='manipulation':choices=[item for item in choices if item['family']=='vla']
        elif role=='showcase':choices=[]
        from robot_profiles import G1_ID
        active_robot=getattr(getattr(self.runtime.sim,'robot_model',None),'profile',G1_ID)
        from robot_profiles import UR3_HAND_E_ID
        choices=[item for item in choices if not item.get('robot_profile_id') or item['robot_profile_id']==active_robot]
        active_definition=next((item for item in resources.get('robot_profiles',[]) if item['id']==active_robot),{})
        if active_robot==UR3_HAND_E_ID:
            from task_workflows import UR3_BLOCK_TEMPLATE
            if inventory is not None:
                # UI publication consumes the worker's validated metadata.
                # Command admission still performs fresh qualification.
                teaching=dict(active_definition.get('automatic_teacher_scope') or {})
                teaching['qualified']=bool(getattr(snapshot,'ready',False) and not getattr(snapshot,'error',None)
                    and active_definition.get('available') is True and active_definition.get('status')=='ready'
                    and active_definition.get('readiness',{}).get('automatic_teacher') is True
                    and teaching.get('qualified') is True)
                if not teaching['qualified']:
                    teaching['reason']=(active_definition.get('reason') or teaching.get('reason')
                        or getattr(snapshot,'error',None) or 'Waiting for validated teacher metadata')
            else:
                # Legacy contexts without a metadata inventory.
                from ur3_hand_e_teacher_gate import status as teacher_status
                teaching=teacher_status()
            for item in choices:
                if item['id']==UR3_BLOCK_TEMPLATE:
                    item.update(available=True,reason='' if teaching['qualified'] else 'Five-anchor physical qualification is pending',automatic_collection=teaching['qualified'],
                        automatic_evaluation=True,qualification_scope=teaching)
                elif item.get('workflow',{}).get('collection',{}).get('method')!='manual':
                    item.update(available=False,reason='Hand-E automatic teacher is not qualified; choose manual demonstration',
                        automatic_collection=False,automatic_evaluation=False)
        if active_definition.get('default_grasp_posture'):
            for item in choices:
                if item.get('workflow',{}).get('success',{}).get('kind')=='pick-place':
                    item['workflow']['posture_profile']=active_definition['default_grasp_posture']
                    defaults=active_definition.get('default_collection_variation',{})
                    for field in ('position_jitter_m','yaw_jitter_rad'):
                        if field in defaults:item['workflow']['collection']['variation'][field]=defaults[field]
                    if 'seed' in defaults:item['workflow']['collection']['seed']=defaults['seed']
        from workcell_catalog import catalogue as workcells,for_environment
        setup=(dict(robot_profiles=list(resources.get('robot_profiles',[])),workstations=list(resources.get('workstations',[])) if getattr(self.runtime,'inventory',None) else workcells(),
            selected_robot_profile_id=getattr(getattr(self.runtime.sim,'robot_model',None),'profile',G1_ID),
            selected_workstation_id=for_environment(self.runtime.sim.environment_contract['id'])) if role=='manipulation' else {})
        if role=='manipulation' and active_robot==UR3_HAND_E_ID:setup['workstations']=workcells(robot_profile_id=active_robot)
        issues=list(getattr(snapshot,'issues',()))
        issues.extend(batch_state.get('issues',[]))
        warning=getattr(snapshot,'error',None)
        if issues:
            first=issues[0]
            detail=first['message']
            if first.get('path') and first['path'] not in detail:detail=f"{first['path']} · {detail}"
            warning=f"{len(issues)} unavailable resource(s) · {first['collection']}/{first['resource_id']} · {detail}"
        operation=self.current_operation()
        guidance_error=self.error or (None if operation and operation.get('error') else warning)
        return dict(schema='dorobot.workflow-workspace.v1',templates=choices,task_specs=specs,**setup,
            datasets=list(resources.get('datasets',[])),reviews=list(reviews),models=models,exports=list(resources.get('exports',[])),
            batches=batch_state['batches'],resource_issues=issues,data_preview=self.browser.state(),
            operation=copy.deepcopy(operation),selected_model_id=self.selected_model,
            model_load_cancellable=self.pending_model is not None,
            active_batch_id=batch_state['active_batch_id'],worker_limit=batch_state['worker_limit'],error=guidance_error,resource_warning=warning)

    def _idle_task(self,task_id):
        active=self.runtime.store.active
        if active and active['task']['id']==task_id:raise ValueError('Save or discard the active episode before editing this task')
        if self.runtime.collection and self.runtime.task_id==task_id:raise ValueError('Stop this task\'s collection session before editing its definition')

    def _batch(self,title,entries,start=True):
        if type(start) is not bool:raise ValueError('start must be boolean')
        batch=self.batches.add(title,entries)
        if start:batch=self.batches.command(batch['id'],'start')
        return dict(message='Experiment batch submitted' if start else 'Experiment batch draft saved',batch=batch)

    def command(self,operation,p):
        r=self.runtime
        if operation=='workflow/setup':
            if getattr(r,'workspace','manipulation')!='manipulation':raise ValueError('Workbench setup belongs to Manipulation')
            if set(p)!={'robot_profile_id','workstation_id'}:raise ValueError('Choose a robot configuration and workbench')
            from robot_profiles import require_runnable_profile
            from workcell_catalog import resolve
            profile=require_runnable_profile(p['robot_profile_id']);cell=resolve(p['workstation_id'],p['robot_profile_id'])
            if not cell['available']:raise ValueError(cell['reason'])
            if self.pending_setup or self.pending_model:raise ValueError('Wait for the current preparation operation')
            from scene_profiles import DEFAULT_SENSOR_PROFILE
            result=r.scenes.command('scene/load',{'id':cell['environment_id'],'observation_profile':DEFAULT_SENSOR_PROFILE,'robot_profile_id':profile['id']})
            if result.get('operation'):
                self.pending_setup=dict(scene_operation_id=result['operation']['id'],robot_profile_id=profile['id'],workstation_id=cell['id'])
                self.begin_operation(dict(kind='setup',phase='preparing',robot_profile_id=profile['id'],workstation_id=cell['id']))
            else:self.begin_operation(dict(kind='setup',phase='completed',robot_profile_id=profile['id'],workstation_id=cell['id']))
            return result
        if operation=='workflow/task/prepare':
            task=r.store.task(p['id'])
            from scene_profiles import normalize_observation_contract
            profile=normalize_observation_contract(task.get('observation_profile'))
            environment=normalize_environment_contract(task.get('environment_contract'))
            from robot_contracts import profile_id,resolve_robot_contract
            resolve_robot_contract(task,verify_model=True)
            from robot_profiles import UR3_HAND_E_ID
            if profile_id(task)==UR3_HAND_E_ID:
                from ur3_hand_e_release import require_task_operation,default_operation
                require_task_operation(task,default_operation())
            if self.pending_setup or self.pending_model:raise ValueError('Wait for the current preparation operation')
            result=r.scenes.command('scene/load',dict(id=environment['id'],observation_profile=profile['id'],robot_profile_id=profile_id(task),task_id=task['id']))
            self.begin_operation(dict(kind='task-prepare',phase='preparing' if result.get('operation') else 'completed',task_id=task['id']))
            if result.get('operation'):self.pending_setup=dict(scene_operation_id=result['operation']['id'])
            return result
        if operation=='workflow/task/duplicate':
            from scene_profiles import normalize_observation_contract
            source=r.store.task(p['id']);new_id=identifier(p['new_id'])
            if (self.root/'tasks'/f'{new_id}.json').exists():raise ValueError('Choose an unused task ID')
            from task_workflows import resolve_workflow
            from robot_contracts import resolve_robot_contract
            return r.store.save_task(new_id,p.get('title',source['title']+' copy'),source['instruction'],
                environment_contract=source.get('environment_contract'),workflow=resolve_workflow(source),
                observation_profile=normalize_observation_contract(source.get('observation_profile')),
                physics_contract=source.get('physics_contract'),robot_contract=resolve_robot_contract(source,verify_model=True),
                **({'operation_contract':source['operation_contract']} if source.get('operation_contract') is not None else {}))
        if operation=='workflow/task/archive':
            task=r.store.task(p['id'])
            if type(p.get('archived')) is not bool:raise ValueError('archived must be boolean')
            if r.store.active and r.store.active['task']['id']==task['id']:raise ValueError('Finish the active episode before archiving this task')
            if r.collection and r.task_id==task['id']:raise ValueError('Stop the collection session before archiving its task')
            task['archived']=p['archived'];task['updated']=time.time()
            from dataset import task_revision
            task['revision']=task_revision(task)
            atomic_json(self.root/'tasks'/(task['id']+'.json'),task)
            return dict(message='Task archive state saved',task=task)
        if operation=='workflow/task/save':
            from environment_catalog import require_capture_layout
            require_capture_layout(getattr(r.sim,'environment_contract',None))
            self._idle_task(p['id'])
            if self.pending_model:raise ValueError('Wait for model preparation before editing its task')
            from robot_contracts import simulation_contract
            from robot_profiles import UR3_HAND_E_ID,require_capture_scope
            robot=simulation_contract(r.sim)
            from task_workflows import UR3_BLOCK_TEMPLATE
            if robot['profile_id']!=UR3_HAND_E_ID and p.get('workflow',{}).get('template_id')==UR3_BLOCK_TEMPLATE:
                raise ValueError('Select the paired UR3 Hand-E configuration for this block task')
            if robot['profile_id']==UR3_HAND_E_ID:
                from robot_contracts import hand_e_selected_scene
                selected=hand_e_selected_scene(r.sim)['operation_contract']
                workflow=p['workflow']
                require_capture_scope(dict(robot_contract=robot,instruction=p['instruction'],workflow=workflow),r.sim.environment_contract)
                return r.store.save_task(p['id'],p['title'],p['instruction'],workflow=workflow,
                    environment_contract=r.sim.environment_contract,physics_contract=selected['physics_contract'],
                    observation_profile=simulation_observation_profile(r.sim),robot_contract=robot,operation_contract=selected)
            if p.get('workflow',{}).get('success',{}).get('kind')=='pick-place':
                if getattr(getattr(r,'scenes',None),'busy',False):
                    raise ValueError('Wait for scene loading to complete before saving this pick-place task')
                if r.sim.environment_contract.get('id')!='g1-nearbench-blocks':
                    raise ValueError('Load the G1 nearbench blocks scene before saving this pick-place task')
            from scene_profiles import DEFAULT_SENSOR_PROFILE
            from robot_contracts import simulation_contract
            new_task=not (self.root/'tasks'/f"{identifier(p['id'])}.json").exists()
            if new_task and simulation_observation_profile(r.sim)['id']!=DEFAULT_SENSOR_PROFILE:
                raise ValueError('Load the default configuration before creating a new task')
            workflow=p['workflow']
            if new_task and workflow.get('success',{}).get('kind')=='pick-place':
                from robot_profiles import get_profile
                from task_workflows import DEFAULT_GRASP_POSTURE,LEGACY_GRASP_POSTURE
                default=get_profile(simulation_contract(r.sim)['profile_id']).get('default_grasp_posture')
                if default and workflow.get('posture_profile') in (None,DEFAULT_GRASP_POSTURE,LEGACY_GRASP_POSTURE):
                    workflow=copy.deepcopy(workflow);workflow['posture_profile']=default
                    defaults=get_profile(simulation_contract(r.sim)['profile_id']).get('default_collection_variation',{})
                    for field in ('position_jitter_m','yaw_jitter_rad'):
                        if field in defaults:workflow['collection']['variation'][field]=defaults[field]
            return r.store.save_task(p['id'],p['title'],p['instruction'],
                environment_contract=r.sim.environment_contract,workflow=workflow,
                observation_profile=simulation_observation_profile(r.sim),robot_contract=simulation_contract(r.sim))
        if operation=='workflow/collect/start':
            from task_workflows import resolve_workflow
            stop_on_failure=p.get('stop_on_failure',False)
            if type(stop_on_failure) is not bool:raise ValueError('stop_on_failure must be boolean')
            task=r.store.task(p['task_id'])
            if task.get('archived'):raise ValueError('Restore this task before collecting demonstrations')
            workflow=resolve_workflow(task)
            if workflow['collection']['method']=='agent':
                from robot_profiles import require_capture_scope
                require_capture_scope(task,r.sim.environment_contract,workflow=workflow,automatic=True)
            method=workflow['collection']['method']
            if method=='agent':
                saved=sum(episode.get('status')=='saved' and episode.get('success') is True for episode in r.store.episodes(task['id']))
                remaining=max(0,workflow['collection']['target_episodes']-saved)
                if not remaining:return dict(message='Target demonstration count already reached; increase the target to collect more')
            r._command('collection/start',dict(task_id=task['id']))
            if method=='agent':
                return r._command('agent/start',dict(episodes=remaining,side=workflow['success']['side'],
                    seed=(workflow['collection']['seed']+len(r.store.episodes(task['id'])))%(2**32),workflow=workflow,
                    stop_on_failure=stop_on_failure))
            return dict(message='Collection session ready; begin an episode and use the configured manual/external controller',method=method)
        if operation=='workflow/collect/stop':
            return r._command('collection/stop',{})
        if operation in ('workflow/episode/review','workflow/episode/review_batch'):
            from data_releases import DataWorkspace
            workspace=DataWorkspace(self.root)
            ids=[p['id']] if operation.endswith('/review') else p['ids']
            if not isinstance(ids,list) or not 1<=len(ids)<=500:raise ValueError('Select 1..500 episodes')
            for episode_id in ids:
                if r.store.active and r.store.active['id']==episode_id:raise ValueError('Finish the active episode before review')
            results=[];errors=[]
            for episode_id in ids:
                review=p['review'] if operation.endswith('/review') else dict(decision=p['decision'],outcome=p.get('outcome','unknown'),notes=p.get('notes',''))
                try:results.append(workspace.review_episode(episode_id,review))
                except (ValueError,OSError,KeyError,TypeError) as error:errors.append(dict(episode_id=episode_id,error=str(error)))
            if errors and not results:raise ValueError('No episode reviews saved: '+errors[0]['error'])
            message=(f'Saved {len(results)} of {len(ids)} episode reviews; {len(errors)} failed' if errors else
                     'Episode review saved without changing raw recordings')
            return dict(message=message,reviews=results,errors=errors,partial=bool(errors))
        if operation=='workflow/data/preview':
            response=self.browser.select(p['id'],p.get('frame_index',0),p.get('modality','rgb'))
            with r.lock:
                for camera in ('head','left_wrist','right_wrist'):r.images.pop('dataset_'+camera,None)
            return response
        if operation=='workflow/dataset/release':
            from data_releases import DataWorkspace
            request=DataWorkspace(self.root).freeze_release_request(p)
            from workflow_snapshots import freeze_release_request
            reference=freeze_release_request(self.root,request)
            return self._batch(p.get('title','Dataset release'),[dict(kind='dataset_release',config=reference,
                source=dict(task_id=p['task_id']))])
        if operation=='workflow/dataset/export':
            from data_releases import resolve_training_snapshot
            frozen=resolve_training_snapshot(self.root,p['release_id'])
            job=r.jobs.start('export',dict(frozen,workflow_release_id=p['release_id']),self.root)
            return dict(message='Frozen dataset training-bundle export started',job=job)
        if operation=='workflow/model/export':
            model=self.model(p['id']);task_id=model.get('task_id') or 'g1-flat-locomotion'
            config=dict(checkpoint=model['checkpoint'],id='g1-model-'+hashlib.sha256(model['id'].encode()).hexdigest()[:24],
                title=p.get('title') or model.get('title') or model['id'],description='Nexus trained task deployment package',
                version='1.0.0',task_id=task_id,workflow_model_id=model['id'])
            return dict(message='Selected model deployment-package export started',job=r.jobs.start('task_package',config,self.root))
        if operation=='workflow/batch/create':return self.create_batch(p)
        if operation=='workflow/batch/control':return self.batches.command(p['id'],p['action'])
        if operation=='workflow/model/import':
            path=Path(p['path']).expanduser()
            if not path.is_file():raise ValueError('Choose an existing model source file')
            if path.suffix.lower()=='.safetensors':
                if p.get('source_profile') in PPO_RUNNERS:
                    selected=p['source_profile']
                    binding(selected).core('contract').load_metadata(path)
                    return self._batch(p.get('title') or path.stem,[dict(kind='locomotion_import',
                        config=dict(checkpoint=str(path.resolve()),backend='zealot-nexus',profile=selected,
                            source_profile=selected,title=p.get('title') or path.stem),
                        source=dict(type='native_walk23_import',profile=selected))])
                if p.get('source_profile')=='zealot-v30-12':
                    return self._batch(p.get('title') or path.stem,[dict(kind='locomotion_import',
                        config=dict(checkpoint=str(path.resolve()),backend='zealot-nexus',
                            source_profile='zealot-v30-12',title=p.get('title') or path.stem),
                        source=dict(type='native_reference_import',profile='zealot-v30-12'))])
                profile=p.get('legacy_profile')
                if profile not in ('gosim-v30-12','gosim-arm18-v2'):raise ValueError('Select the explicit GOSIM actor profile')
                return self._batch(p.get('title') or path.stem,[dict(kind='locomotion_import',
                    config=dict(checkpoint=str(path.resolve()),legacy_profile=profile,device='cpu',title=p.get('title') or path.stem),
                    source=dict(type='legacy_actor_import',profile=profile))])
            if path.suffix.lower()!='.zip':raise ValueError('Import a Nexus module package ZIP or an explicitly profiled GOSIM safetensors actor')
            return r.modules.background('import',lambda:r.modules.registry.import_package(str(path.resolve())))
        if operation=='workflow/model/load':return self.load_model(p)
        if operation=='workflow/model/run':
            if not r.modules.active:raise ValueError('Load a model and wait until ready before running')
            return r._command('module/run',dict(id=r.modules.active['id']))
        if operation=='workflow/model/pause':return r._command('module/pause',{})
        if operation=='workflow/model/unload':
            if self.pending_model:
                self.pending_model=None;self.operation=None;self.selected_model=None
                return dict(message='Pending model load cancelled; scene transaction will finish safely')
            result=r._command('module/unload',{});self.selected_model=None;self.operation=None;return result
        if operation=='workflow/report/observe':return r._command('replay',p)
        raise ValueError('Unknown workflow operation')

    def create_batch(self,p):
        kind=p['kind']
        if kind not in ('locomotion_train','locomotion_test','vla_train','vla_test'):raise ValueError('Choose a supported training or evaluation recipe')
        config=p.get('config',{})
        if not isinstance(config,dict):raise ValueError('Experiment configuration must be an object')
        config=json.loads(json.dumps(config,allow_nan=False));seeds=p.get('seeds',[42])
        if kind.endswith('_test') and not p.get('model_ids'):raise ValueError('Select at least one model for batch testing')
        if not isinstance(seeds,list) or not 1<=len(seeds)<=32:raise ValueError('Provide 1..32 seeds')
        for seed in seeds:_integer(seed,'seed',0,2**32-1)
        if kind=='vla_train' and config.get('resume_mode')=='full' and len(seeds)>1:
            raise ValueError('Full continuation restores checkpoint RNG; use weights initialization for independent seed experiments')
        models=[self.model(model_id) for model_id in p.get('model_ids',[])]
        if kind.endswith('_test') and not models:raise ValueError('Select at least one model to test')
        expected='rl' if kind.startswith('locomotion') else 'vla'
        if any(model['family']!=expected for model in models):raise ValueError('Selected models belong to another workflow')
        if expected=='vla' and any(model.get('task_id')!=p.get('task_id') for model in models):raise ValueError('Selected model belongs to another task')
        if expected=='vla':
            task_id=p.get('task_id')
            if not task_id:raise ValueError('Select the task before training or testing')
            config['task_id']=task_id
            if p.get('release_id'):config['release_id']=p['release_id']
            if kind=='vla_train' and not config.get('release_id'):raise ValueError('Publish and select an immutable dataset version before training')
            if config.get('release_id'):
                from data_releases import resolve_training_snapshot
                frozen=resolve_training_snapshot(self.root,config['release_id'])
                if frozen['task_snapshot']['id']!=task_id:raise ValueError('Dataset version belongs to another task')
                config.update(frozen)
        entries=[]
        for model in models or [None]:
            for seed in seeds:
                child=copy.deepcopy(config);child['seed']=seed
                if p.get('title'):child.setdefault('title',p['title'])
                if model:child['checkpoint']=model['checkpoint']
                if model and model.get('backend')=='zealot-nexus':
                    if child.get('backend') not in (None,'zealot-nexus'):
                        raise ValueError('Selected model belongs to the native Zealot backend')
                    child['backend']='zealot-nexus'
                    from native_profiles import WALK23,REFERENCE25
                    selected=model.get('runner',REFERENCE25)
                    if child.get('profile',selected)!=selected:raise ValueError('Selected native model belongs to a different robot profile')
                    if selected in PPO_RUNNERS:child['profile']=selected
                if child.get('backend')=='zealot-nexus':
                    from native_profiles import profile,WALK23,validate_command
                    if profile(child.get('profile')) in PPO_RUNNERS:
                        validate_command(child.get('command'),child['profile'])
                        from zealot_walk23_jobs import freeze_configuration
                        child=freeze_configuration(child,kind)
                if (kind=='vla_train' and len(seeds)>1 and child.get('resume_mode','auto')!='weights'
                        and child.get('checkpoint') and (Path(child['checkpoint'])/'trainer.pt').is_file()):
                    raise ValueError('Full continuation restores checkpoint RNG; choose weights initialization for independent seeds')
                if kind=='vla_test' and not child.get('release_id'):
                    release_id=model.get('dataset_release_id')
                    if not release_id:raise ValueError('Select a fixed evaluation dataset version before testing this model')
                    from data_releases import resolve_training_snapshot
                    child.update(resolve_training_snapshot(self.root,release_id))
                if expected=='vla':
                    from robot_profiles import require_training_profile,require_policy_profile
                    from robot_contracts import profile_id,resolve_robot_contract,is_hand_e,validate_hand_e_operation,data_physics
                    frozen_task=child.get('task_snapshot') or self.runtime.store.task(p['task_id'])
                    frozen_robot=resolve_robot_contract(frozen_task,verify_model=not is_hand_e(frozen_task))
                    if kind=='vla_test' and is_hand_e(frozen_task):
                        data_physics(frozen_task)
                        child['operation_contract']=validate_hand_e_operation(child.get('operation_contract',frozen_task.get('operation_contract')),frozen_robot)
                    (require_training_profile if kind=='vla_train' else require_policy_profile)(profile_id(frozen_task))
                entries.append(dict(kind=kind,config=child,source=dict(task_id=p.get('task_id'),
                    release_id=child.get('release_id'),model_id=model['id'] if model else None,seed=seed)))
        if len(entries)>128:raise ValueError('Limit a batch to 128 experiments')
        return self._batch(p.get('title','Experiment batch'),entries,p.get('start',True))

    def load_model(self,p):
        r=self.runtime;model=self.model(p['id'])
        if hasattr(r,'workspace'):
            from business_workspaces import guard_runner
            guard_runner(r.workspace,model.get('runner') or ('g1-locomotion' if model['family']=='rl' else 'smolvla'))
        r.modules.check_control_available();r.modules.require_idle_operation()
        if r.modules.active:raise ValueError('Unload the current model before loading another')
        if r.native_motion:raise ValueError('Finish or cancel the native motion before loading a model')
        if r.collection or r.running:raise ValueError('Stop collection and pause the scene before loading a model')
        device=p.get('device','auto');timeout=p.get('timeout_seconds',20.)
        if device not in ('auto','cpu','cuda','mps'):raise ValueError('Unknown model device')
        if type(timeout) not in (int,float) or not 1<=timeout<=300:raise ValueError('Run duration must be within 1..300 seconds')
        from task_packages import _configuration
        options=dict(device='cpu' if model['family']=='rl' else device,timeout_seconds=timeout)
        if 'command' in p:options['command']=p['command']
        runner=model.get('runner') or ('g1-locomotion' if model['family']=='rl' else 'smolvla')
        options=_configuration(options,runner=runner)
        from scene_profiles import normalize_observation_contract
        frozen_profile=normalize_observation_contract(model.get('observation_profile')) if runner=='smolvla' else None
        current_profile=simulation_observation_profile(r.sim) if runner=='smolvla' else None
        robot_mismatch=False;robot_options={}
        if runner=='smolvla':
            from robot_contracts import profile_id,resolve_robot_contract,simulation_contract
            from robot_profiles import require_policy_profile
            # Inventory records can be compact; the checkpoint is authoritative.
            pinned=model if model.get('robot_contract') is not None else json.loads((Path(model['checkpoint'])/'g1-contract.json').read_text(encoding='utf-8'))
            from robot_contracts import is_hand_e,hand_e_selected_scene,require_hand_e_scene
            hand_e=is_hand_e(pinned)
            frozen_robot=resolve_robot_contract(pinned,verify_model=not hand_e)
            require_policy_profile(profile_id(pinned))
            if hand_e:require_hand_e_scene(pinned,hand_e_selected_scene(r.sim))
            robot_mismatch=frozen_robot!=simulation_contract(r.sim)
            robot_options={'robot_profile_id':profile_id(pinned)}
        if normalize_environment_contract(model.get('environment_contract'))!=normalize_environment_contract(r.sim.environment_contract) or frozen_profile!=current_profile or robot_mismatch:
            if self.pending_model:raise ValueError('A model is already being prepared')
            target=normalize_environment_contract(model.get('environment_contract'))
            r.scenes.command('scene/load',dict(id=target['id'],**robot_options,**({'observation_profile':frozen_profile['id']} if frozen_profile else {})))
            self.pending_model=dict(p);self.selected_model=model['id']
            self.begin_operation(dict(kind='load',phase='running',stage='scene',model_id=model['id']))
            return dict(message='Model scene preparation accepted; model loading will follow',operation=self.operation)
        self.selected_model=model['id']
        def prepare():
            from task_packages import export_task_package,_task_side
            digest=hashlib.sha256(model['id'].encode()).hexdigest()[:24];module_id='local-model-'+digest
            registry=r.modules.registry
            if model.get('module_id'):
                entry=next(entry for entry in registry.list() if entry['id']==model['module_id'])
                side=_task_side(entry['manifest']['task']) or 'left'
                registry.configure(entry['id'],dict(options,side=side))
                registry.set_enabled(entry['id'],True)
                return registry.resolve(entry['id'])
            existing=next((entry for entry in registry.list() if entry['id']==module_id),None)
            if existing is None:
                output=self.root/'model-packages'/module_id
                package=output/'task-package.zip'
                if not package.exists():
                    report=export_task_package(dict(checkpoint=model['checkpoint'],output=str(output),id=module_id,
                        title=model['title'],description='Local training checkpoint',task_id=model.get('task_id') or module_id))
                    package=Path(report['package'])
                registry.import_package(str(package))
            entry=next(entry for entry in registry.list() if entry['id']==module_id)
            side=_task_side(entry['manifest']['task']) or 'left'
            registry.configure(module_id,dict(options,side=side))
            registry.set_enabled(module_id,True)
            return registry.resolve(module_id)
        return r.modules.background('load',prepare)

    def poll(self):
        r=self.runtime;inventory=getattr(r,'inventory',None)
        pending=getattr(self,'pending_setup',None)
        if pending and not r.scenes.busy:
            result=r.scenes.operation or {}
            matched=result.get('id')==pending['scene_operation_id'] and result.get('phase')=='completed'
            self.operation.update(phase='completed' if matched else 'failed',
                **({} if matched else {'error':result.get('error','Workbench preparation did not complete')}))
            self.pending_setup=None
        jobs=inventory.get_snapshot().jobs if inventory else ()
        # Inventory I/O is asynchronous: the prior job's report can arrive after
        # the single worker has started its successor. Reconcile a new immutable
        # snapshot once, rather than restricting enrichment to Jobs.current.
        self.batches.poll(job_summaries=jobs if jobs is not self._batch_summary_jobs else ())
        self._batch_summary_jobs=jobs
        if self.pending_model and not r.scenes.busy:
            request=self.pending_model;self.pending_model=None
            try:
                target=normalize_environment_contract(self.model(request['id']).get('environment_contract'))
                if target!=normalize_environment_contract(r.sim.environment_contract):raise ValueError('Model scene preparation failed; the previous scene was preserved')
                model=self.model(request['id'])
                if model.get('runner','smolvla' if model['family']=='vla' else 'g1-locomotion')=='smolvla':
                    from scene_profiles import normalize_observation_contract
                    if normalize_observation_contract(model.get('observation_profile'))!=simulation_observation_profile(r.sim):
                        raise ValueError('Model observation preparation failed; the previous observation profile was preserved')
                self.operation=None;self.load_model(request)
            except Exception as error:
                self.operation=dict(kind='load',phase='failed',model_id=request['id'],error=str(error))
        images=self.browser.poll()
        if images:
            with r.lock:r.images.update(images)

    def close(self):self.browser.close()
