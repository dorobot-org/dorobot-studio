from native_ppo_profiles import PPO_RUNNERS,binding
"""Small read-only workflow inventories; called by the metadata I/O worker."""
import copy
import math
import json
from pathlib import Path
from dataset import identifier
from scene_profiles import normalize_observation_contract


def _metrics(value,fields):
    """Copy selected small JSON values without visiting trajectories/provenance."""
    if not isinstance(value,dict):return {}
    result={}
    for key in fields:
        item=value.get(key)
        if key not in value:continue
        if item is None or type(item) in (bool,int,float):result[key]=item
        elif isinstance(item,str):result[key]=item[:2048]
        elif isinstance(item,(list,tuple)) and len(item)<=8 and all(x is None or type(x) in (bool,int,float) for x in item):result[key]=list(item)
    return result


def compact_action_projections(results):
    if not isinstance(results,(list,tuple)):return None
    summaries=[]
    for result in results:
        value=result.get('action_projection_summary') if isinstance(result,dict) else None
        if value is None:continue
        if not isinstance(value,dict):raise ValueError('Invalid action projection summary')
        actions=value.get('actions');projected=value.get('projected_actions')
        if type(actions) is not int or type(projected) is not int or not 0<=projected<=actions:
            raise ValueError('Invalid action projection counts')
        for key in ('max_abs_delta','max_range_fraction','projected_fraction'):
            number=value.get(key)
            if type(number) not in (int,float) or not math.isfinite(number) or number<0:
                raise ValueError('Invalid action projection metric: '+key)
        fraction=projected/actions if actions else 0.
        if abs(value['projected_fraction']-fraction)>1e-7:raise ValueError('Inconsistent action projection fraction')
        summaries.append(value)
    if not summaries:return None
    actions=sum(value['actions'] for value in summaries);projected=sum(value['projected_actions'] for value in summaries)
    return dict(actions=actions,projected_actions=projected,projected_fraction=projected/actions if actions else 0.,
        max_abs_delta=max(value['max_abs_delta'] for value in summaries),
        max_range_fraction=max(value['max_range_fraction'] for value in summaries),
        reported_episodes=len(summaries),total_episodes=len(results))


def compact_evaluation(report):
    """Public metrics, not the full on-disk evaluation/actor/source document."""
    if not isinstance(report,dict):return None
    result=_metrics(report,('schema','contract','base_mode','evaluation_kind','requires_manual_review',
        'success_rate','success_definition','success_rate_95_wilson','success_rate_ci95','ci95',
        'survival_rate','successes','scored_episodes','total_episodes','episodes','trials','failed_episodes',
        'cancelled_episodes','validation_loss','smoke_only','dataset_release_id','dataset_release_sha256','runner'))
    quality=report.get('quality_summary')
    if isinstance(quality,dict):
        result['quality_summary']=_metrics(quality,('strict_pass_rate','motion_tracking_pass_rate','qualified_episodes',
            'duration_eligible_episodes','tracking_passed_episodes','total_episodes',
            'gait_certified','scope','contact_diagnostic_episodes','successes','scored_episodes','trials',
            'motion_tracking_passes','motion_tracking_pass_rate_95_wilson','survival_rate','minimum_seconds',
            'min_actual_seconds','terminal_episodes','fall_episodes','zero_reset_episodes',
            'max_abs_heading_rad','max_abs_cross_track_m'))
    if isinstance(report.get('results'),(list,tuple)):
        result['episode_count']=len(report['results'])
        projection=compact_action_projections(report['results'])
        if projection is not None:result['action_projection_summary']=projection
    protocol=report.get('evaluation_protocol')
    if isinstance(protocol,dict):
        result['evaluation_protocol']={key+'_count':len(protocol[key]) for key in ('cases','seeds') if isinstance(protocol.get(key),(list,tuple))}
    return result


def compact_source(source):
    result=_metrics(source,('kind','path','sha256','resume','transfer_validation','source_build_provenance_verified',
        'type','profile','legacy_profile','task_id','release_id','model_id','seed'))
    if isinstance(source,dict) and isinstance(source.get('provenance'),dict):
        result['provenance_summary']=_metrics(source['provenance'],('source_build_provenance_verified','scope'))
    return result


def compact_job_summary(summary):
    if not isinstance(summary,dict):return None
    result={}
    for key in ('evaluation','model_evaluation'):
        if key in summary:result[key]=compact_evaluation(summary[key])
    fields={
        'validation':('schema','task_id','valid','error_count','episodes','samples','smoke_only','dataset_sha256','release_id','release_sha256'),
        'checkpoint':('schema','directory','relative_directory','artifact','training_step','final','bytes','sha256'),
        'training_summary':('requested_steps','completed_steps','training_step','checkpoint','cancelled',
            'batch_size','microbatch_size','samples','requested_samples','training_batch_implementation','loss_reduction'),
    }
    for key,selected in fields.items():
        if key in summary:result[key]=_metrics(summary[key],selected)
    validation=summary.get('validation')
    if isinstance(validation,dict):
        for key in ('errors','warnings'):
            if isinstance(validation.get(key),(list,tuple)):
                result['validation'][key]=[item[:512] for item in validation[key][:5] if isinstance(item,str)]
    training=summary.get('training_summary')
    if isinstance(training,dict) and isinstance(training.get('execution'),dict):
        result['training_summary']['execution']=_metrics(training['execution'],('requested','device','precision','torch'))
    return result


def read_json(path):
    import stat
    path=Path(path)
    info=path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_size>4*1024*1024:
        raise ValueError('Missing or oversized resource metadata: '+path.name)
    return json.loads(path.read_text(encoding='utf-8'))


def _checkpoint_files(directory,job):
    candidates=[]
    if job['kind'].startswith('locomotion_'):
        pointer=job.get('checkpoint') or {}
        if (directory/'policy.zip').is_file():candidates=[('final' if pointer.get('final') else 'saved',directory/'policy.zip')]
        if (directory/'policy.safetensors').is_file():candidates.append(('final' if pointer.get('final') else 'saved',directory/'policy.safetensors'))
        candidates.extend((path.stem,path) for path in sorted(directory.glob('checkpoint-*.zip')))
        candidates.extend((path.parent.name,path) for path in sorted(directory.glob('checkpoints/iteration-*/policy.safetensors')))
        candidates.extend((path.parent.name,path) for path in sorted(directory.glob('checkpoints/update-*/policy.safetensors')))
    else:
        pointer=job.get('checkpoint') or {}
        relative=pointer.get('relative_directory')
        if relative:candidates.append(('final' if pointer.get('final') else Path(relative).name,directory/relative))
        checkpoints=directory/'checkpoints'
        if checkpoints.is_dir():candidates.extend((path.name,path) for path in sorted(checkpoints.iterdir()) if path.is_dir() and not path.name.startswith('.'))
        if (directory/'policy/g1-contract.json').is_file():candidates.append(('final',directory/'policy'))
    return candidates


def _checkpoint_record(directory,job,jobs,checkpoint,entry):
    if not checkpoint.is_relative_to(directory.resolve()):raise ValueError('Model path escaped its training job')
    if not checkpoint.exists():raise ValueError('Checkpoint files are missing')
    contract=read_json(checkpoint.with_suffix('.json') if entry['family']=='rl' else checkpoint/'g1-contract.json')
    if entry['family']=='rl' and checkpoint.suffix=='.safetensors':
        from native_profiles import checkpoint_contract,PPO_RUNNERS
        from environment_catalog import normalize_environment_contract
        native,contract=checkpoint_contract(checkpoint,tensors=False)
        entry.update(backend=native.BACKEND,runner=native.RUNNER,reference=contract['reference'],
            environment_contract=normalize_environment_contract(None),
            training_step=contract.get('training_step',0),resume_modes=contract.get('resume_modes',['weights']),
            training_recipe=copy.deepcopy(contract.get('training_parameters',{})),
            task_config={},seed=contract.get('seed'),inference_only=contract.get('inference_only',False),
            quality_status=contract.get('quality_status','not_evaluated'),source=compact_source(contract.get('source')))
        entry['training_recipe']['backend']=native.BACKEND
        if native.RUNNER in PPO_RUNNERS:
            from zealot_walk23_job_training import capabilities
            entry.update(capabilities(contract))
            entry['training_recipe']['profile']=native.RUNNER
            entry['promotion_readiness']=binding(native.RUNNER).promotion()
            entry['completed_iterations']=contract.get('completed_iterations')
            entry['checkpoint_role']=contract.get('checkpoint_role','source')
            entry['command']=contract.get('command',[.3,0.,0.])
            entry['source_qualification']=copy.deepcopy(contract.get('qualification',{}))
        for evaluation in jobs:
            config=evaluation.get('config',{})
            if (evaluation.get('kind')=='locomotion_test' and config.get('checkpoint')
                    and Path(config['checkpoint']).resolve()==checkpoint):
                entry['evaluations'].append(dict(id=evaluation['id'],status=evaluation['status'],
                    report=compact_evaluation(evaluation.get('evaluation') or {})))
        return [entry]
    from physics_contract import physics_contract,require_physics_contract
    mode='floating' if entry['family']=='rl' else 'fixed'
    require_physics_contract(contract.get('physics_contract'),physics_contract(mode),mode)
    if entry['family']=='rl' and contract.get('contract')!='dorobot.g1-flat-locomotion.v2':
        raise ValueError('Legacy locomotion models need explicit conversion and fresh evaluation')
    entry.update(training_step=contract.get('training_step',0),environment_contract=contract.get('environment_contract'),
        physics_contract=contract.get('physics_contract'),model_sha256=contract.get('model_sha256'),
        task_id=(contract.get('task') or {}).get('id') if entry['family']=='vla' else entry['task_id'],
        inference_only=contract.get('inference_only',False),quality_status=contract.get('quality_status','not_evaluated'),
        source=compact_source(contract.get('source')))
    if entry['family']=='vla':
        for field in ('robot_profile_id','robot_contract','action_names'):
            if field in contract:entry[field]=copy.deepcopy(contract[field])
        entry.update(observation_profile=normalize_observation_contract(contract.get('observation_profile')),
                     resume_modes=['weights','full'] if (checkpoint/'trainer.pt').is_file() else ['weights'],
                     seed=contract.get('seed'),
                     action_label_source=contract.get('action_label_source','slewed_command'),
                     training_recipe=contract.get('training_recipe',{}))
    else:
        # Declarative inheritance metadata only: no model, tensor,
        # optimizer deserialization or simulator allocation here.
        entry.update(task_config=copy.deepcopy(contract.get('task',{})),
                     training_recipe=copy.deepcopy(contract.get('ppo',{})),seed=contract.get('seed'))
    for evaluation in jobs:
        config=evaluation.get('config',{})
        if evaluation.get('kind') not in ('locomotion_test','vla_test'):continue
        if config.get('checkpoint') and Path(config['checkpoint']).resolve()==checkpoint:
            entry['evaluations'].append(dict(id=evaluation['id'],status=evaluation['status'],
                report=compact_evaluation(evaluation.get('evaluation') or evaluation.get('model_evaluation'))))
    return [entry]


def checkpoint_models(root,jobs,scan=None):
    root=Path(root).resolve();models=[]
    for job in jobs:
        if job.get('kind') not in ('locomotion_train','locomotion_import','vla_train'):continue
        if job.get('status') not in ('completed','cancelled','interrupted'):continue
        job_id=identifier(job['id']);directory=root/'jobs'/job_id
        def read_checkpoints():
            seen=set();rows=[]
            for suffix,checkpoint in _checkpoint_files(directory,job):
                checkpoint=checkpoint.absolute()
                if checkpoint in seen:continue
                seen.add(checkpoint)
                model_id=job_id+'-'+identifier(suffix)
                entry=dict(id=model_id,title=job.get('config',{}).get('title') or model_id,
                    family='rl' if job['kind'].startswith('locomotion_') else 'vla',job_id=job_id,
                    checkpoint=str(checkpoint),status='available',compatible=True,reason='',
                    task_id=job.get('config',{}).get('task_id'),dataset_release_id=job.get('config',{}).get('release_id'),
                    created=job.get('finished',job.get('created')),training_status=job.get('status'),evaluations=[])
                def load():return _checkpoint_record(directory,job,jobs,checkpoint.resolve(),dict(entry))
                if scan is not None:
                    rows+=scan.rows('models',checkpoint,load,identifier=model_id,fallback=entry)
                else:
                    try:rows+=load()
                    except (OSError,ValueError,KeyError,TypeError,AttributeError) as error:
                        rows.append(dict(entry,status='unavailable',compatible=False,reason=str(error)))
            return rows
        models+=scan.rows('job_models',directory,read_checkpoints,identifier=job_id) if scan is not None else read_checkpoints()
    return models


def _registered_model(folder,role):
    identifier(folder.name);manifest=read_json(folder/'manifest.json')
    runner=manifest.get('runner')
    if runner not in ('smolvla','g1-locomotion','zealot-g1-reference25',*PPO_RUNNERS):return []
    if role=='rl' and runner=='smolvla' or role=='manipulation' and runner!='smolvla':return []
    install=read_json(folder/'module.json')
    checkpoint=(folder/manifest['checkpoint_relative']).resolve()
    if not checkpoint.is_relative_to(folder.resolve()):raise ValueError('Module model path escapes its directory')
    contract_path=(folder/manifest['model']['contract_relative']).resolve()
    if not contract_path.is_relative_to(folder.resolve()):raise ValueError('Module contract path escapes its directory')
    contract=read_json(contract_path)
    return [dict(id='module-'+folder.name,module_id=folder.name,title=manifest['title'],
        family='rl' if runner in ('g1-locomotion','zealot-g1-reference25',*PPO_RUNNERS) else 'vla',checkpoint=str(checkpoint),
        runner=runner,backend='zealot-nexus' if runner in ('zealot-g1-reference25',*PPO_RUNNERS) else None,
        reference=contract.get('reference'),
        task_id=manifest['task']['id'] if runner=='smolvla' else None,status='available',compatible=True,reason='',
        environment_contract=manifest.get('environment_contract'),training_step=contract.get('training_step',0),
        observation_profile=normalize_observation_contract(contract.get('observation_profile')) if runner=='smolvla' else None,
        source_type='imported-module',enabled=install['enabled'],evaluations=[],
        resume_modes=[] if runner in PPO_RUNNERS[1:] and contract.get('inference_only') else ['warm_start'] if runner in PPO_RUNNERS else ['weights'] if runner in ('smolvla','zealot-g1-reference25') else [],
        seed=contract.get('seed'),
        action_label_source=contract.get('action_label_source','slewed_command') if runner=='smolvla' else None,
        training_recipe=contract.get('training_recipe',{}) if runner=='smolvla' else dict(profile=runner,backend='zealot-nexus') if runner in PPO_RUNNERS else {},
        task_config=copy.deepcopy(contract.get('task',{})) if runner=='g1-locomotion' else None,
        quality_status=contract.get('quality_status','not_evaluated'),
        **({'source_qualification':copy.deepcopy(contract.get('qualification',{})),
            'supports_resume':False,'supports_warm_start':True,
            'resume_reason':'Deployment weights only; use weight initialization. Committed optimizer/RNG state is not packaged.',
            'checkpoint_role':contract.get('checkpoint_role','source'),
            'promotion_readiness':binding(runner).promotion(),
            'completed_iterations':contract.get('completed_iterations')} if runner in PPO_RUNNERS else {}),
        **({field:copy.deepcopy(contract[field]) for field in ('robot_profile_id','robot_contract','model_sha256','action_names') if field in contract} if runner=='smolvla' else {}))]


def registered_models(root,scan=None,role=None):
    directory=Path(root)/'modules'
    def read_directory(path):
        models=[]
        folders=scan.children(path,folders=True) if scan is not None else sorted(p for p in path.iterdir() if p.is_dir())
        for folder in folders:
            if folder.name.startswith(('.', 'local-model-')):continue
            if scan is not None:
                models+=scan.rows('models',folder,lambda:_registered_model(folder,role),identifier='module-'+folder.name,
                    fallback={'id':'module-'+folder.name,'module_id':folder.name,'title':folder.name,'family':None,'runner':None})
            else:
                try:models+=_registered_model(folder,role)
                except (OSError,ValueError,KeyError,TypeError) as error:
                    models.append(dict(id='module-'+folder.name,title=folder.name,family=None,runner=None,status='unavailable',compatible=False,reason=str(error)))
        return models
    if scan is not None:return scan.collection('registered_models',directory,read_directory,optional=True)
    return read_directory(directory) if directory.is_dir() else []


def read_resources(root,tasks,episodes,jobs,*,scan=None,role=None,legacy=False):
    from data_releases import DataWorkspace
    result=dict(datasets=[],reviews=[]) if role=='rl' else DataWorkspace(root).metadata_snapshot(scan)
    from native_ppo_profiles import STRAIGHT23,STAND23
    if role!='manipulation' and not legacy:
        for runner,key in ((STRAIGHT23,'straight_promotion'),(STAND23,'stand_promotion')):
            promotion=lambda selected=runner:[binding(selected).promotion()]
            rows=scan.rows('native_profile',runner,promotion,identifier=runner,
                fallback={'status':'unavailable','available':False,'reason':'Native backend metadata unavailable','receipt_sha256':None}) if scan is not None else promotion()
            result[key]=rows[0]
    result['models']=checkpoint_models(root,jobs,scan=scan)+registered_models(root,scan=scan,role=role)
    result['exports']=[]
    for job in jobs:
        if job.get('kind') not in ('export','task_package'):continue
        config=job.get('config',{});report=job.get('export') or {}
        name=report.get('package') or report.get('bundle')
        path=(str(Path(root)/'jobs'/job['id']/name) if name and not Path(name).is_absolute() else name)
        result['exports'].append(dict(id=job['id'],status=job['status'],kind=job['kind'],path=path,
            error=job.get('error'),model_id=config.get('workflow_model_id'),release_id=config.get('workflow_release_id') or config.get('release_id'),
            bytes=report.get('bytes'),sha256=report.get('sha256')))
    return result
