"""SmolVLA fine tuning using upstream policy, processors and flow-matching loss.

Data stays lossless RGB PNG + metric depth. The policy consumes three RGB images,
language and measured joint state; depth and TCP poses remain available for analysis.
"""
import hashlib
import math
import json
import os
import shutil
import time
import zipfile
from pathlib import Path
import numpy as np
from PIL import Image
from assets import ROOT, ASSETS
from dataset import Store, atomic_json, episode_files, hash_part, json_bytes
from simulation import ACTION_NAMES, CAMERAS
from devices import execution_profile, rng_state, restore_rng
from checkpoints import checkpoint_steps, publish_checkpoint
from measurement_provenance import FIELD as MEASUREMENT_FIELD, provenance_from, require_provenance_match
from scene_profiles import normalize_observation_contract
from physics_contract import physics_contract, normalize_physics_contract, require_physics_contract
from environment_catalog import normalize_environment_contract,load_environment
from robot_contracts import (resolve_robot_contract,require_robot_match,model_for_profile,
                             action_names as robot_action_names,camera_shapes,data_physics,hand_e_bundle_payload)
from robot_profiles import G1_ID,G1_23_ID,UR3_HAND_E_ID
from training_batches import (PreparedSampler, batch_options, backward_microbatches,
                              BATCH_IMPLEMENTATION, LOSS_REDUCTION, LABEL_PREPARATION,
                              IMAGE_AUGMENTATIONS,image_augmentation_recipe,augment_training_rgb)

CONTRACT='dorobot.g1-smolvla.v1'


def selected_frames(store, ids, release=None):
    result=[]
    for eid in ids:
        directory=store.root/'episodes'/eid
        episode=(release['episodes'][eid]['header'] if release else json.loads((directory/'episode.json').read_text(encoding='utf-8')))
        bounds=release['episodes'][eid]['review']['frame_range'] if release else [0,episode['frames']]
        frames=[]
        for i in range(*bounds):
            value=json.loads((directory/f'{i:06d}.json').read_text(encoding='utf-8'));value['_source_frame_index']=i;frames.append(value)
        result.append((directory,episode,frames))
    return result


ACTION_LABEL_SOURCES=('slewed_command','requested_target')
SAMPLING_STRATEGIES=('uniform','decision-balanced')


def action_label(frame, source='slewed_command', *, robot_model=None):
    """Choose an explicit training command without rewriting recorded evidence.

    The plant accepts a requested joint goal and applies its own bounded slew.
    Historical ``action`` values describe the setpoint already executed at the
    observation timestamp. They remain available for old model continuation.
    """
    if source not in ACTION_LABEL_SOURCES:raise ValueError('Unknown action label source')
    robot=resolve_robot_contract(frame)
    hand_e=robot['profile_id']==UR3_HAND_E_ID
    if hand_e:data_physics(frame)
    names_order=robot['action_names']
    if source=='slewed_command':value=frame['action']
    else:
        names=frame.get('joint_names');targets=frame.get('target_positions')
        if robot['profile_id']==G1_ID:
            from nexus_model import joint_limits
            limits=joint_limits()
        elif hand_e:
            if robot_model is not None and (robot_model.profile!=UR3_HAND_E_ID or robot_model.digest!=robot['model_sha256']):
                raise ValueError('Requested-target robot model differs from the frozen frame')
            limits={c['name']:tuple(c['bounds']) for c in robot['model_contract']['controller']['coordinates']}
        else:
            robot_model=robot_model or model_for_profile(robot['profile_id'],require_ready=False)
            if robot_model.digest!=robot['model_sha256']:raise ValueError('Requested-target robot model differs from the frozen frame')
            limits={c['name']:(c['lower'],c['upper']) for c in robot_model.controller}
        if (not isinstance(names,list) or any(not isinstance(name,str) for name in names)
                or len(names)!=len(limits) or set(names)!=set(limits) or not isinstance(targets,list)
                or len(targets)!=len(names)):
            raise ValueError('Requested-target training requires recorded joint_names and target_positions; collect compatible data')
        if any(isinstance(v,(bool,np.bool_)) or not isinstance(v,(int,float,np.integer,np.floating)) for v in targets):
            raise ValueError('Requested-target labels require numeric positions, not booleans or strings')
        if not np.isfinite(np.asarray(targets,dtype=float)).all():raise ValueError('Requested-target positions must all be finite')
        for name,v in zip(names,targets):
            lower,upper=limits[name]
            tolerance=0. if hand_e else 1e-6
            if not lower-tolerance<=v<=upper+tolerance:raise ValueError('Requested-target position exceeds the canonical joint limits')
        keys=names_order[:12] if hand_e else [name if name not in ('left_gripper','right_gripper') else name.split('_')[0]+'_dex1_finger_joint_1' for name in names_order]
        try:
            value=[targets[names.index(name)] for name in keys]
            if hand_e:
                measured=dict(zip(names,targets,strict=True))
                from ur3_hand_e_model import SLIDERS
                value.extend(.05-sum(measured[name] for name in SLIDERS[side]) for side in ('left','right'))
            elif robot_model is not None:
                for i,side in enumerate(('left','right')):
                    value[-2+i]=robot_model.width(targets[names.index(side+'_dex1_finger_joint_1')],targets[names.index(side+'_dex1_finger_joint_2')])
        except ValueError as error:raise ValueError('Requested-target labels are missing an actuated joint') from error
    if any(isinstance(v,(bool,np.bool_)) or not isinstance(v,(int,float,np.integer,np.floating)) for v in value):
        raise ValueError('Action labels require numeric positions')
    value=np.asarray(value,dtype=np.float32)
    if value.shape!=(len(names_order),) or not np.isfinite(value).all():raise ValueError('Action labels must match the frozen robot action vector')
    return value


def statistics(episodes, action_label_source='slewed_command', *, prepared_labels=None):
    robot=resolve_robot_contract(episodes[0][1]);dimension=len(robot['action_names'])
    for _,episode,_ in episodes:require_robot_match(episode,{'robot_contract':robot})
    result={}
    for key,field in [('observation.state','observation'),('action','action')]:
        values=(np.concatenate(prepared_labels,axis=0) if key=='action' and prepared_labels is not None else
                np.asarray([action_label(f,action_label_source) if key=='action' else f[field] for _,_,frames in episodes for f in frames],dtype=np.float32))
        if values.ndim!=2 or values.shape[1]!=dimension or not np.isfinite(values).all():raise ValueError('Training values exceed the frozen robot float32 contract')
        result[key]=dict(mean=values.mean(0).tolist(),std=np.maximum(values.std(0),1e-3).tolist())
    return validate_statistics(result,dimension)


def validate_statistics(stats, dimension=16):
    for key in ('observation.state','action'):
        for name in ('mean','std'):
            try:value=np.asarray(stats[key][name],dtype=np.float32)
            except (KeyError,TypeError,ValueError) as error:raise ValueError(f'Missing/invalid normalization {key}.{name}') from error
            if value.shape!=(dimension,) or not np.isfinite(value).all() or (name=='std' and (value<=0).any()):
                raise ValueError(f'Invalid normalization {key}.{name}')
    return stats


def validate_checkpoint_task(manifest, task, kind, resume_mode='auto',*,prepared_model=None):
    # Weights initialization may change task semantics, never robot morphology.
    require_robot_match(manifest,task,verify_model=True,prepared_model=prepared_model)
    provenance_from(manifest)
    source=manifest.get('task')
    if not isinstance(source,dict) or any(not isinstance(source.get(key),str) or not source[key].strip() for key in ('id','instruction')):
        raise ValueError('Checkpoint has no frozen task identity/instruction')
    same=all(source[key]==task[key] for key in ('id','instruction'))
    if not same and not (kind=='vla_train' and resume_mode=='weights'):
        raise ValueError('Checkpoint frozen task ID/instruction differs from this task; select its original task/model. A title-only rename is allowed')
    if normalize_observation_contract(manifest.get('observation_profile'))!=normalize_observation_contract(task.get('observation_profile')):
        raise ValueError('Checkpoint camera observation profile differs from the task; legacy and balanced inputs cannot be resumed or evaluated together')
    require_physics_contract(manifest.get('physics_contract'),task.get('physics_contract'))
    source_environment=normalize_environment_contract(manifest.get('environment_contract'))
    if 'workflow' in source or 'workflow' in task:
        from task_workflows import task_semantics
        if task_semantics(source)!=task_semantics(task) and not (kind=='vla_train' and resume_mode=='weights'):
            raise ValueError('Checkpoint goal/success conditions differ from this task; use its original task or explicit weights initialization')
    if normalize_environment_contract(source.get('environment_contract'))!=source_environment:
        raise ValueError('Checkpoint task environment differs from its model contract')
    if (source_environment!=normalize_environment_contract(task.get('environment_contract'))
            and not (kind=='vla_train' and resume_mode=='weights')):
        raise ValueError('Checkpoint environment differs from this task; only explicit weights initialization may cross environments')


def evaluation_side(task, side=None):
    from task_packages import _task_side
    expected=_task_side(task)
    if side is not None and side not in ('left','right'):raise ValueError('Evaluation side must be left or right')
    if expected is not None and side is not None and side!=expected:raise ValueError('Evaluation side differs from the frozen task')
    value=side or expected
    if value is None:raise ValueError('This evaluation is a single-arm reach benchmark; task must identify left/right, or supply an explicit side. It cannot score an unspecified general task')
    return value


def rollout_spec(task, side=None):
    """Legacy reach remains compatible; typed manual tasks never acquire a marker."""
    from task_workflows import resolve_workflow
    workflow=resolve_workflow(task)
    if 'workflow' not in task:
        arm=evaluation_side(task,side)
        workflow=resolve_workflow(dict(task,instruction=f'Move the {arm} gripper'))
    elif workflow['success']['kind'] in ('reach','pick-place'):
        arm=workflow['success']['side']
        if side is not None and side!=arm:raise ValueError('Evaluation side differs from the task workflow')
    return workflow


def success_interval(successes, count):
    """95% Wilson interval, with an explicit denominator; no score for zero trials."""
    if not count:return None
    z=1.959963984540054;p=successes/count;den=1+z*z/count
    center=(p+z*z/(2*count))/den
    half=z*math.sqrt(p*(1-p)/count+z*z/(4*count*count))/den
    return [max(0.,center-half),min(1.,center+half)]


def validate_job_parameters(config):
    if config.get('kind') not in ('vla_train','vla_test'):return
    if config.get('image_augmentation','none') not in IMAGE_AUGMENTATIONS:raise ValueError('Unsupported image augmentation recipe')
    fields=[('seed',42,0,2**32-1)]
    if config['kind']=='vla_train':fields += [('steps',100,1,1000000),('batch_size',1,1,64),('checkpoint_count',2,0,20)]
    else:fields += [('episodes',3,1,100)]
    if 'smoke_steps' in config:fields += [('smoke_steps',10,1,1000)]
    for key,default,lo,hi in fields:
        value=config.get(key,default)
        if type(value)!=int or not lo<=value<=hi:raise ValueError(f'{key} must be an integer in {lo}..{hi}')
    if config['kind']=='vla_train':
        if 'microbatch_size' in config and (type(config['microbatch_size']) is not int or not 1<=config['microbatch_size']<=64):
            raise ValueError('microbatch_size must be an integer in 1..64')
        # With continuation either value may be inherited after reading the
        # checkpoint. Check their relationship now only when both are explicit.
        if not config.get('checkpoint') or ('batch_size' in config and 'microbatch_size' in config):batch_options(config)
    if config.get('resume_mode','auto') not in ('auto','weights','full'):raise ValueError('resume_mode must be auto, weights or full')
    if 'learning_rate' in config:
        value=config['learning_rate']
        if type(value) not in (int,float) or not np.isfinite(value) or not 0<value<=.1:raise ValueError('Invalid learning rate')
    if config.get('action_label_source','requested_target') not in ACTION_LABEL_SOURCES:
        raise ValueError('Unknown action label source')
    if config.get('sampling_strategy','uniform') not in SAMPLING_STRATEGIES:
        raise ValueError('Unknown training sampling strategy')
    for name in ('chunk_size','n_action_steps'):
        if name in config and (type(config[name]) is not int or not 1<=config[name]<=100):
            raise ValueError(f'{name} must be an integer in 1..100')
    if 'chunk_size' in config and config.get('n_action_steps',1)>config['chunk_size']:
        raise ValueError('Executed action steps cannot exceed the predicted chunk')
    if 'vision_cache_mib' in config and (type(config['vision_cache_mib']) is not int or not 0<=config['vision_cache_mib']<=4096):
        raise ValueError('vision_cache_mib must be an integer in 0..4096')


def export(config, store, validation, *, prepared_model=None):
    out=Path(config['output']); task=config.get('task_snapshot') or store.task(config['task_id'])
    robot=require_robot_match(validation,task,verify_model=True,prepared_model=prepared_model)
    data_physics(task);data_physics(validation)
    asset_manifest,asset_payload=(hand_e_bundle_payload(task,prepared_model=prepared_model)
        if robot['profile_id']==UR3_HAND_E_ID else (None,None))
    batch_size,microbatch_size=batch_options(config)
    release=None
    if config.get('release_id'):
        from data_releases import DataWorkspace
        release=DataWorkspace(store.root).release(config['release_id'])
    if not validation['valid'] or validation.get('task_instruction')!=task['instruction']:
        raise ValueError('Export task instruction differs from the validated snapshot; restore the original instruction or create a new task')
    if normalize_observation_contract(validation.get('observation_profile'))!=normalize_observation_contract(task.get('observation_profile')):
        raise ValueError('Export camera observation profile differs from the validated task')
    require_physics_contract(validation.get('physics_contract'),task.get('physics_contract'))
    environment=normalize_environment_contract(validation.get('environment_contract'))
    if normalize_environment_contract(task.get('environment_contract'))!=environment:
        raise ValueError('Export environment differs from the validated task')
    spec=dict(schema=CONTRACT,task=task,validation=validation,model_sha256=validation['model_sha256'],observation_profile=normalize_observation_contract(validation.get('observation_profile')),
        physics_contract=normalize_physics_contract(validation.get('physics_contract')),environment_contract=environment,
        training_measurement_provenance=provenance_from(validation,'measurement_provenance'),
        policy='lerobot/smolvla_base',input_cameras=dict(zip(CAMERAS,['camera1','camera2','camera3'])),
        robot_profile_id=resolve_robot_contract(task)['profile_id'],robot_contract=resolve_robot_contract(task),
        action_names=robot_action_names(task),normalization='upstream LeRobot MEAN_STD, training episodes only',
        training=dict(steps=config.get('steps',20000),batch_size=batch_size,
                      microbatch_size=microbatch_size,learning_rate=config.get('learning_rate',1e-4),device='auto',seed=config.get('seed',42),
                      scheduler=config.get('scheduler','upstream'),training_batch_implementation=BATCH_IMPLEMENTATION,
                      loss_reduction=LOSS_REDUCTION,label_preparation=LABEL_PREPARATION,
                      action_label_source=config.get('action_label_source','requested_target'),
                      chunk_size=config.get('chunk_size',10),n_action_steps=config.get('n_action_steps',2),
                      sampling_strategy=config.get('sampling_strategy','uniform')),
        format='dorobot.g1-episode.v1; lossless RGB PNG and float32 metric-depth NPZ',
        instructions='Extract in a project directory; mise trust; mise run g1:setup --offline-training; mise run g1:train-bundle . --validate-only; mise run g1:train-bundle .')
    augmentation=config.get('image_augmentation','photometric-mild-v1' if resolve_robot_contract(task)['profile_id']!=G1_ID else 'none')
    if asset_manifest is not None:spec['robot_asset_manifest']=asset_manifest
    spec['training'].update(image_augmentation=augmentation,image_augmentation_recipe=image_augmentation_recipe(augmentation))
    if release:spec.update(release_id=release['id'],dataset_release_sha256=release['release_sha256'])
    atomic_json(out/'training-spec.json',spec)
    final=out/'training-bundle.zip'; pending=out/'training-bundle.zip.incomplete'
    if final.exists() or pending.exists():raise ValueError('Export destination already exists; start a new export job')
    ids=validation['training']+validation['validation']+validation.get('test',[])
    def header(eid):return release['episodes'][eid]['header'] if release else json.loads((store.root/'episodes'/eid/'episode.json').read_text(encoding='utf-8'))
    files={}; total=sum(1 for eid in ids for _ in episode_files(header(eid))); done=0
    with zipfile.ZipFile(pending,'w',zipfile.ZIP_DEFLATED) as z:
        def add(name,value):
            z.writestr(name,value); files[name]=dict(bytes=len(value),sha256=hashlib.sha256(value).hexdigest())
        add('training-spec.json',(out/'training-spec.json').read_bytes())
        for p in sorted((ROOT/'tools/g1_workbench').glob('*.py')):add('tools/g1_workbench/'+p.name,p.read_bytes())
        for p in sorted((ROOT/'tools/g1_workbench').glob('requirements*.txt')):add('tools/g1_workbench/'+p.name,p.read_bytes())
        add('mise.toml',(ROOT/'mise.toml').read_bytes())
        native=ROOT/'crates/nexus-sim-runtime'
        for p in [native/'Cargo.toml',native/'Cargo.lock',*sorted((native/'src').rglob('*'))]:
            if p.is_file():add(p.relative_to(ROOT).as_posix(),p.read_bytes())
        add(f'workbench-data/tasks/{config["task_id"]}.json',(json.dumps(task,indent=2,ensure_ascii=False)+'\n').encode('utf-8'))
        # Pin the exact scene definition with offline data. Future catalog
        # revisions must not relabel or invalidate the historical package.
        from environment_catalog import retain_environment_definition
        definition=load_environment(environment['id'])
        from environment_catalog import environment_contract
        if environment_contract(definition)!=environment:raise ValueError('Export scene definition differs from the validated dataset')
        retain_environment_definition(definition,store.root)
        definition_path=store.root/'environment-definitions'/f'{environment["sha256"]}.json'
        add(f'workbench-data/environment-definitions/{environment["sha256"]}.json',definition_path.read_bytes())
        if release:add(f'workbench-data/datasets/{release["id"]}.json',json_bytes(release))
        readme_title='Hand-E offline training bundle' if asset_manifest is not None else 'G1 training bundle'
        readme_assets=('The exact prepared Hand-E robot model, mesh payload and BSD notices are included under the robot_asset_manifest in training-spec.json and verified by bundle-manifest.json. Offline training uses these included assets and does not require live asset publication or the original project asset cache. '
            if asset_manifest is not None else
            'The exact prepared custom G1 23-axis robot assets are included and verified by bundle-manifest.json; offline training does not require the original project asset cache. '
            if robot['profile_id']==G1_23_ID else '')
        add('README.md',('# '+readme_title+'\n\nThis package trains SmolVLA from offline recorded data. It includes the pinned Rust simulation source/lockfile for provenance. '+readme_assets+
            'It contains no built simulator or presentation assets. Live simulation, scene-based policy execution and online RL require the complete project.\n\n1. Install mise, extract here, then run `mise trust`.\n2. Run `mise run g1:setup --offline-training` (optional `--wheel cuda` on NVIDIA Windows/Linux). This installs Python training dependencies.\n3. Run `mise run g1:train-bundle . --validate-only`.\n4. Run `mise run g1:train-bundle . --device auto --steps 20000`.\n\nTo continue, supply `--checkpoint <previous-output>/policy --output <new-output>`.\nSource episodes are immutable; overrides belong in command options/config.json.\nThe first model load downloads pinned tokenizer/config and, for fresh training, base weights.\nMPS/CUDA support must be tested on the target host; auto records the actual device.\nSuccess of one training run does not establish task performance.\n').encode('utf-8'))
        for eid in ids:
            directory=store.root/'episodes'/eid; episode=header(eid); digest=hashlib.sha256()
            if episode['status']!='saved':raise ValueError(f'Episode changed after validation: {eid}')
            for name in episode_files(episode):
                if (out/'cancel').exists():raise InterruptedError('Export cancelled; incomplete ZIP is not a published bundle')
                raw=json_bytes(episode) if release and name=='episode.json' else (directory/name).read_bytes()
                hash_part(digest,name,raw);add(f'workbench-data/episodes/{eid}/{name}',raw);done+=1
                if done%50==0 or done==total:atomic_json(out/'progress.json',dict(phase='exporting',step=done,total=total))
            if digest.hexdigest()!=validation['episode_sha256'][eid]:raise ValueError(f'Episode data changed during export: {eid}')
        if asset_payload is not None:
            for name,raw in asset_payload.items():add(name,raw)
        else:
            add('data/g1_workbench/assembly.json',(ASSETS/'assembly.json').read_bytes())
            add('data/g1_workbench/robot-reference-contract.json',json_bytes(resolve_robot_contract({})['model_contract']))
            # Legacy requested-target labels use the original portable URDF.
            add('data/g1_workbench/g1_workbench.urdf',(ASSETS/'g1_workbench.urdf').read_bytes())
            add('data/g1_workbench/sources/UNITREE-LICENSE',(ASSETS/'sources/UNITREE-LICENSE').read_bytes())
        if robot['profile_id']==G1_23_ID:
            # A standalone bundle carries the exact prepared model and source
            # declarations used by its labels. It never substitutes legacy URDF.
            model=model_for_profile(robot['profile_id'],require_ready=False)
            from g1_23_model import CACHE,SOURCE
            add((CACHE/'current.json').relative_to(ROOT).as_posix(),(CACHE/'current.json').read_bytes())
            for name in ('sources.json','custom-dex1.json'):
                add((SOURCE/name).relative_to(ROOT).as_posix(),(SOURCE/name).read_bytes())
            for name in ['assembly.json',*sorted(model.assembly['files'])]:
                path=model.asset_root/name
                if not path.resolve().is_relative_to(model.asset_root.resolve()):raise ValueError('Prepared model payload escapes asset root')
                add(path.relative_to(ROOT).as_posix(),path.read_bytes())
        for scene in sorted((ASSETS/'scenes').glob('*.json')):
            add('data/g1_workbench/scenes/'+scene.name,scene.read_bytes())
        z.writestr('bundle-manifest.json',json.dumps(dict(schema='dorobot.g1-training-bundle.v1',files=files,dataset_sha256=validation['dataset_sha256']),indent=2))
    pending.replace(final)
    with final.open('rb') as stream:digest=hashlib.file_digest(stream,'sha256').hexdigest()
    atomic_json(out/'export.json',dict(bundle='training-bundle.zip',bytes=final.stat().st_size,sha256=digest,files=len(files),dataset_sha256=validation['dataset_sha256']))
    atomic_json(out/'progress.json',dict(phase='completed',step=total,total=total))


def setup_policy(device, checkpoint=None, *, chunk_size=None, n_action_steps=None, robot_contract=None,prepared_model=None):
    import torch
    from lerobot.configs import FeatureType,PolicyFeature,PreTrainedConfig
    from lerobot.policies.smolvla.configuration_smolvla import SmolVLAConfig
    from lerobot.policies.smolvla.modeling_smolvla import SmolVLAPolicy
    from prepare_vla import prepare
    execution=execution_profile(device,torch=torch); device=execution['device']
    base,vlm=prepare(include_base=checkpoint is None)
    source=str(checkpoint) if checkpoint else base
    identity={'robot_contract':robot_contract} if robot_contract is not None else {}
    if checkpoint:
        saved=json.loads((Path(checkpoint)/'g1-contract.json').read_text(encoding='utf-8'))
        if robot_contract is not None:require_robot_match(saved,identity,verify_model=True,prepared_model=prepared_model)
        else:identity=saved
    robot=resolve_robot_contract(identity);dimension=len(robot['action_names']);shapes=camera_shapes(identity)
    cfg=PreTrainedConfig.from_pretrained(source)
    if not isinstance(cfg,SmolVLAConfig): raise ValueError('Selected checkpoint is not SmolVLA')
    cfg.device=device; cfg.vlm_model_name=vlm; cfg.load_vlm_weights=False
    if checkpoint:
        expected={'observation.state':(dimension,),**{f'observation.images.camera{i+1}':(3,*shapes[name]) for i,name in enumerate(CAMERAS)}}
        if (set(cfg.input_features)!=set(expected) or any(tuple(cfg.input_features[k].shape)!=shape for k,shape in expected.items())
                or 'action' not in cfg.output_features or tuple(cfg.output_features['action'].shape)!=(dimension,)):
            raise ValueError('Checkpoint input/output dimensions differ from its frozen robot contract')
    cfg.input_features={'observation.state':PolicyFeature(type=FeatureType.STATE,shape=(dimension,))}
    cfg.input_features.update({f'observation.images.camera{i+1}':PolicyFeature(type=FeatureType.VISUAL,shape=(3,*shapes[name])) for i,name in enumerate(CAMERAS)})
    cfg.output_features={'action':PolicyFeature(type=FeatureType.ACTION,shape=(dimension,))}
    # Preserve the checkpoint's runtime recipe on load. Fresh experiments use
    # a one-second horizon and re-observe after two 10 Hz control intervals.
    if chunk_size is not None:cfg.chunk_size=chunk_size
    elif checkpoint is None:cfg.chunk_size=10
    if n_action_steps is not None:cfg.n_action_steps=n_action_steps
    elif checkpoint is None:cfg.n_action_steps=2
    if not 1<=cfg.n_action_steps<=cfg.chunk_size:raise ValueError('Executed action steps exceed prediction horizon')
    # The upstream policy owns resize/padding, tokenization, masks and flow matching.
    # The released checkpoint mixes BF16 frozen VLM weights and FP32 expert weights.
    # Config-only construction defaults some VLM modules to FP32. Preserve the file's
    # dtypes before safetensors' strict loader; never ignore missing or mismatched keys.
    from safetensors import safe_open
    from safetensors.torch import load_model
    policy=SmolVLAPolicy(cfg)
    weights=str(Path(source)/'model.safetensors')
    dtypes={'F32':torch.float32,'BF16':torch.bfloat16,'F16':torch.float16,'I64':torch.int64}
    with safe_open(weights,framework='pt',device='cpu') as tensors:
        keys=set(tensors.keys())
        for name,param in policy.state_dict(keep_vars=True).items():
            if name not in keys: continue # Tied tensors are verified by the strict loader.
            value=tensors.get_slice(name)
            if list(param.shape)!=value.get_shape(): raise ValueError(f'Checkpoint shape mismatch: {name}')
            dtype=dtypes[value.get_dtype()]
            if param.dtype!=dtype: param.data=param.data.to(dtype=dtype)
    load_model(policy,weights,strict=True,device='cpu')
    if execution['precision']=='float32': policy.float()
    policy.to(device); policy.eval()
    policy.g1_execution=execution
    return policy


def sample(episodes, rng, chunk, action_label_source='slewed_command',sampling_strategy='uniform', *, prepared_labels=None,image_augmentation='none'):
    import torch
    if sampling_strategy not in SAMPLING_STRATEGIES:raise ValueError('Unknown training sampling strategy')
    episode_index=int(rng.integers(len(episodes)))
    directory,episode,frames=episodes[episode_index]
    # Initial decisions share a neutral robot state but vary visually. An
    # explicit balanced recipe gives them half the draws while retaining
    # uniform closed-loop trajectory supervision in the other half.
    index=0 if sampling_strategy=='decision-balanced' and rng.random()<.5 else int(rng.integers(len(frames)))
    frame=frames[index]
    value={'observation.state':torch.tensor(frame['observation'],dtype=torch.float32),'task':episode['task']['instruction']}
    for i,name in enumerate(CAMERAS):
        source_index=frame.get('_source_frame_index',index)
        with Image.open(directory/f'{source_index:06d}-{name}.png') as image:
            value[f'observation.images.camera{i+1}']=torch.from_numpy(np.array(image).copy()).permute(2,0,1).float()/255.
    # Upstream AddBatchDimension only expands scalar actions, not action chunks.
    labels=(prepared_labels[episode_index][np.minimum(index+np.arange(chunk),len(frames)-1)] if prepared_labels is not None else
            np.asarray([action_label(frames[min(index+i,len(frames)-1)],action_label_source) for i in range(chunk)]))
    value['action']=torch.tensor(labels,dtype=torch.float32).unsqueeze(0)
    value['action_is_pad']=torch.tensor([index+i>=len(frames) for i in range(chunk)]).unsqueeze(0)
    return augment_training_rgb(value,image_augmentation)


def run(config,*,prepared_model=None,runtime_model=None,_adapter_qualification=None):
    out=Path(config['output']); out.mkdir(parents=True,exist_ok=True)
    validate_job_parameters(config)
    atomic_json(out/'progress.json',dict(phase='validating dataset',steps=0))
    store=Store(config['data_root']); release=None
    if config.get('release_id'):
        from data_releases import DataWorkspace,resolve_training_snapshot
        workspace=DataWorkspace(store.root); release=workspace.release(config['release_id'])
        if config.get('task_id') and config['task_id']!=release['task_id']:raise ValueError('Dataset release belongs to a different task')
        if config.get('dataset_release_sha256') and config['dataset_release_sha256']!=release['release_sha256']:raise ValueError('Dataset release differs from the queued job snapshot')
        config.update(resolve_training_snapshot(store.root,config['release_id']));config['task_id']=release['task_id']
    if 'task_snapshot' not in config:config['task_snapshot']=store.task(config['task_id'])
    task=config['task_snapshot']
    from robot_contracts import is_hand_e,validate_hand_e_operation
    if config.get('kind')=='vla_test' and is_hand_e(task):
        validate_hand_e_operation(config.get('operation_contract'),resolve_robot_contract(task))
        if runtime_model is None:raise ValueError('Hand-E batch evaluation requires an explicitly selected runtime model; no factory inference is permitted')
    if prepared_model is not None:
        resolve_robot_contract(task,verify_model=True,prepared_model=prepared_model)
        data_physics(task)
    if config.get('kind') in ('vla_train','vla_test'):
        from robot_profiles import require_training_profile,require_policy_profile
        if is_hand_e(task) and config['kind']=='vla_train':
            from hand_e_adapters import validate_task,_Qualification
            validate_task(task,prepared_model=prepared_model)
            if _adapter_qualification is not None:
                if type(_adapter_qualification) is not _Qualification:raise ValueError('Invalid Hand-E qualification context')
                _adapter_qualification.training(config,task,prepared_model)
            else:require_training_profile(UR3_HAND_E_ID)
        else:
            if _adapter_qualification is not None:raise ValueError('Qualification is limited to Hand-E CPU training')
            (require_training_profile if config['kind']=='vla_train' else require_policy_profile)(resolve_robot_contract(task)['profile_id'])
    if not isinstance(task,dict) or task.get('id')!=config['task_id'] or not isinstance(task.get('instruction'),str) or not task['instruction'].strip():
        raise ValueError('Frozen task snapshot is invalid')
    if 'episode_ids' not in config:config['episode_ids']=[e['id'] for e in store.episodes(config['task_id']) if e['status']=='saved']
    atomic_json(out/'config.json',config)
    try:
        progress=lambda step,total:atomic_json(out/'progress.json',dict(phase='validating dataset',step=step,total=total))
        cancelled=lambda:(out/'cancel').exists()
        validation=(workspace.validate_release(config['release_id'],progress=progress,cancelled=cancelled,prepared_model=prepared_model) if release else
                    store.validate(config['task_id'],episode_ids=config['episode_ids'],task_snapshot=task,progress=progress,cancelled=cancelled,prepared_model=prepared_model))
    except InterruptedError:
        atomic_json(out/'progress.json',dict(phase='cancelled',step=0));return
    atomic_json(out/'validation.json',validation)
    if not validation['valid']: raise ValueError('Data validation failed: '+str(validation['errors'][:5]))
    if MEASUREMENT_FIELD in config:
        require_provenance_match(config[MEASUREMENT_FIELD],provenance_from(validation,'measurement_provenance'))
    if 'observation_profile' in config and normalize_observation_contract(config['observation_profile'])!=validation['observation_profile']:
        raise ValueError('Configured camera observation profile differs from the frozen dataset')
    if 'physics_contract' in config:require_physics_contract(config['physics_contract'],validation['physics_contract'])
    if 'environment_contract' in config and normalize_environment_contract(config['environment_contract'])!=validation['environment_contract']:
        raise ValueError('Configured environment differs from the frozen dataset')
    if config.get('dataset_sha256') and config['dataset_sha256']!=validation['dataset_sha256']:raise ValueError('Bundle dataset changed after export')
    if config['kind']=='validate':
        atomic_json(out/'progress.json',dict(phase='completed',step=validation['samples'],total=validation['samples']));return
    if config['kind']=='export':
        try:export(config,store,validation,prepared_model=prepared_model)
        except InterruptedError:atomic_json(out/'progress.json',dict(phase='cancelled'))
        return
    if config['kind'] not in ('vla_train','vla_test'):raise ValueError('Unsupported VLA job kind')
    if (out/'cancel').exists():atomic_json(out/'progress.json',dict(phase='cancelled'));return
    checkpoint=config.get('checkpoint');source_manifest={};source_stats=None
    if checkpoint:
        manifest=json.loads((Path(checkpoint)/'g1-contract.json').read_text(encoding='utf-8'))
        source_manifest=manifest
        if manifest['schema']!=CONTRACT or manifest['model_sha256']!=validation['model_sha256'] or manifest['action_names']!=robot_action_names(task) or manifest.get('cameras')!=list(CAMERAS) or manifest.get('fps')!=10: raise ValueError('VLA checkpoint model/action/camera contract mismatch')
        validate_checkpoint_task(manifest,task,config['kind'],config.get('resume_mode','auto'),prepared_model=prepared_model)
        if config['kind']=='vla_test':
            if is_hand_e(manifest):data_physics(manifest)
            else:require_physics_contract(manifest.get('physics_contract'),physics_contract())
        source_stats=validate_statistics(json.loads((Path(checkpoint)/'dataset-stats.json').read_text(encoding='utf-8')),len(robot_action_names(task)))
        if config['kind']=='vla_train' and config.get('resume_mode','auto')=='weights':
            # Weights-only initialization uses the selected training split's
            # normalization, including when data changes within the same scene.
            # Full optimizer continuation retains its frozen normalization.
            source_stats=None
    elif config['kind']=='vla_test': raise ValueError('Choose a trained SmolVLA checkpoint directory')
    if config['kind']=='vla_test':rollout_spec(task,config.get('side'))
    fresh_recipe=config['kind']=='vla_train' and (not checkpoint or config.get('resume_mode','auto')=='weights')
    source_label=source_manifest.get('action_label_source','slewed_command')
    if source_label not in ACTION_LABEL_SOURCES:raise ValueError('Unsupported checkpoint action label semantics')
    label_source=config.get('action_label_source','requested_target' if fresh_recipe else source_label)
    if checkpoint and label_source!=source_label:
        if config['kind']!='vla_train' or config.get('resume_mode')!='weights':
            raise ValueError('Changing action label semantics requires explicit weights initialization, not optimizer continuation')
        source_stats=None
    requested_chunk=config.get('chunk_size',10 if fresh_recipe else None)
    requested_actions=config.get('n_action_steps',2 if fresh_recipe else None)
    if checkpoint and config['kind']=='vla_train' and not fresh_recipe:
        saved_config=json.loads((Path(checkpoint)/'config.json').read_text(encoding='utf-8'))
        if ((requested_chunk is not None and requested_chunk!=saved_config['chunk_size'])
                or (requested_actions is not None and requested_actions!=saved_config['n_action_steps'])):
            raise ValueError('Changing the action horizon requires explicit weights initialization')
    import torch
    from lerobot.policies.smolvla.processor_smolvla import make_smolvla_pre_post_processors
    seed=int(config.get('seed',42)); torch.manual_seed(seed); np.random.seed(seed)
    torch.set_num_threads(2); rng=np.random.default_rng(seed)
    requested_device=config.get('device','auto')
    execution=execution_profile(requested_device,torch=torch); device=execution['device']
    atomic_json(out/'execution.json',execution)
    training=selected_frames(store,validation['training'],release); heldout=selected_frames(store,validation['validation'],release)
    source_recipe=source_manifest.get('training_recipe',{}) if not fresh_recipe else {}
    augmentation=config.get('image_augmentation',source_recipe.get('image_augmentation',
        'photometric-mild-v1' if fresh_recipe and resolve_robot_contract(task)['profile_id']!=G1_ID else 'none'))
    image_augmentation_recipe(augmentation)
    if checkpoint and not fresh_recipe and augmentation!=source_recipe.get('image_augmentation','none'):
        raise ValueError('Changing image augmentation requires explicit weights initialization')
    sampler=PreparedSampler(training,label_source,image_augmentation=augmentation,prepared_model=prepared_model) if config['kind']=='vla_train' else None
    stats=source_stats if source_stats is not None else statistics(training,label_source,prepared_labels=sampler.labels if sampler else None)
    atomic_json(out/'dataset-stats.json',stats)
    atomic_json(out/'progress.json',dict(phase='loading pinned model',steps=0))
    robot=resolve_robot_contract(task,verify_model=True,prepared_model=prepared_model)
    policy=setup_policy(device,checkpoint,chunk_size=requested_chunk,n_action_steps=requested_actions,robot_contract=robot,prepared_model=prepared_model)
    tensor_stats={k:{n:torch.tensor(v,dtype=torch.float32) for n,v in fields.items()} for k,fields in stats.items()}
    pre,post=make_smolvla_pre_post_processors(policy.config,tensor_stats)
    manifest=dict(schema=CONTRACT,model_sha256=validation['model_sha256'],action_names=robot['action_names'],robot_profile_id=robot['profile_id'],robot_contract=robot,
                  cameras=list(CAMERAS),fps=10,seed=seed,smoke_only=validation['smoke_only'],
                  lerobot='0.6.0',torch=torch.__version__,device=device,execution=execution,task=task,action_label_source=label_source,
                  observation_profile=validation['observation_profile'],physics_contract=validation['physics_contract'],environment_contract=validation['environment_contract'],dataset_sha256=validation['dataset_sha256'],training_episodes=validation['training'],validation_episodes=validation['validation'],
                  training_measurement_provenance=provenance_from(validation,'measurement_provenance'))
    if release:manifest.update(dataset_release_id=release['id'],dataset_release_sha256=release['release_sha256'],test_episodes=validation['test'])
    if config['kind']=='vla_train':
        from dataclasses import asdict
        steps=int(config.get('steps',100))
        if not 1<=steps<=1000000: raise ValueError('Invalid training steps')
        resume_mode=config.get('resume_mode','auto')
        if resume_mode not in ('auto','weights','full'):raise ValueError('resume_mode must be auto, weights or full')
        has_trainer=bool(checkpoint and (Path(checkpoint)/'trainer.pt').is_file())
        if resume_mode=='full' and not has_trainer:raise ValueError('Full continuation requires trainer.pt; choose weights for a warm start')
        restore_optimizer=has_trainer and resume_mode!='weights'
        if restore_optimizer:
            manifest['requested_seed']=seed
            manifest['seed']=source_manifest.get('seed',seed)
        old_recipe=source_manifest.get('training_recipe',{}) if restore_optimizer else {}
        batch_size,microbatch_size=batch_options(config,old_recipe)
        sampling_strategy=config.get('sampling_strategy',old_recipe.get('sampling_strategy','uniform'))
        if sampling_strategy not in SAMPLING_STRATEGIES:raise ValueError('Unsupported checkpoint sampling strategy')
        if restore_optimizer:
            manifest['resume_sampling_changed']=sampling_strategy!=old_recipe.get('sampling_strategy','uniform')
            manifest['resume_batch_size_changed']=batch_size!=old_recipe.get('batch_size',1)
            manifest['resume_microbatch_changed']=microbatch_size!=old_recipe.get('microbatch_size',1)
            manifest['resume_training_batch_implementation_changed']=old_recipe.get('training_batch_implementation','serial-single-sample-v1')!=BATCH_IMPLEMENTATION
        preset=policy.config.get_optimizer_preset()
        learning_rate=float(config.get('learning_rate',old_recipe.get('optimizer',{}).get('lr',preset.lr)))
        if not np.isfinite(learning_rate) or not 0<learning_rate<=.1:raise ValueError('Invalid learning rate')
        preset.lr=learning_rate
        optimizer=preset.build([p for p in policy.parameters() if p.requires_grad])
        schedule_name=config.get('scheduler',old_recipe.get('scheduler','constant' if restore_optimizer else 'upstream'))
        if schedule_name not in ('constant','upstream'):raise ValueError('scheduler must be constant or upstream')
        schedule_steps=int(old_recipe.get('schedule_steps',steps))
        scheduler=None
        if schedule_name=='upstream':
            scheduler_preset=policy.config.get_scheduler_preset()
            decay_ratio=scheduler_preset.decay_lr/scheduler_preset.peak_lr
            scheduler_preset.peak_lr=learning_rate;scheduler_preset.decay_lr=learning_rate*decay_ratio
            scheduler=scheduler_preset.build(optimizer,num_training_steps=schedule_steps)
        manifest['training_recipe']=dict(optimizer=asdict(preset),scheduler=schedule_name,schedule_steps=schedule_steps,
                                         batch_size=batch_size,microbatch_size=microbatch_size,
                                         training_batch_implementation=BATCH_IMPLEMENTATION,loss_reduction=LOSS_REDUCTION,label_preparation=LABEL_PREPARATION,
                                         requested_samples=steps*batch_size,additional_steps=steps,checkpoint_count=int(config.get('checkpoint_count',2)),
                                         action_label_source=label_source,chunk_size=policy.config.chunk_size,n_action_steps=policy.config.n_action_steps,
                                         sampling_strategy=sampling_strategy,image_augmentation=augmentation,
                                         image_augmentation_recipe=image_augmentation_recipe(augmentation))
        atomic_json(out/'training-recipe.json',manifest['training_recipe'])
        initial_step=0
        if restore_optimizer:
            saved=torch.load(Path(checkpoint)/'trainer.pt',map_location='cpu',weights_only=True)
            if config.get('learning_rate') is not None and not np.isclose(saved['optimizer']['param_groups'][0].get('initial_lr',saved['optimizer']['param_groups'][0]['lr']),learning_rate):
                raise ValueError('Changing LR with optimizer continuation is ambiguous; choose resume_mode=weights')
            if config.get('scheduler') is not None and schedule_name!=old_recipe.get('scheduler','constant'):
                raise ValueError('Changing scheduler requires resume_mode=weights')
            optimizer.load_state_dict(saved['optimizer']); initial_step=int(saved['step'])
            if scheduler is not None:
                if 'scheduler' not in saved:raise ValueError('Checkpoint has no scheduler state; choose weights warm start')
                scheduler.load_state_dict(saved['scheduler'])
            torch.set_rng_state(saved['torch_rng'].cpu()); rng.bit_generator.state=json.loads(saved['numpy_rng'])
            source_device=saved.get('device',source_manifest.get('device'))
            if source_device==device:restore_rng(torch,device,saved.get('accelerator_rng',saved.get('cuda_rng')))
            manifest['resume']='optimizer and RNG state restored where device-compatible; changes to batch/microbatch or kernels may change subsequent accelerator draws and floating-point results'
            manifest['resume_source_device']=source_device
            manifest['resume_dataset_changed']=source_manifest.get('dataset_sha256')!=validation['dataset_sha256']
        elif checkpoint: manifest['resume']='weights warm start; optimizer/RNG initialized for this run'
        if checkpoint:
            manifest['source_environment_contract']=normalize_environment_contract(source_manifest.get('environment_contract'))
            manifest['resume_environment_changed']=manifest['source_environment_contract']!=manifest['environment_contract']
            manifest['source_checkpoint']=str(Path(checkpoint).resolve())
            manifest['source_training_step']=initial_step if restore_optimizer else source_manifest.get('training_step')
        def save_checkpoint(relative, completed, final=False):
            def save(directory):
                policy.save_pretrained(directory)
                pre.save_pretrained(directory);post.save_pretrained(directory)
                state=dict(optimizer=optimizer.state_dict(),step=initial_step+completed,device=device,torch_rng=torch.get_rng_state(),numpy_rng=json.dumps(rng.bit_generator.state))
                if scheduler is not None:state['scheduler']=scheduler.state_dict()
                accelerator_rng=rng_state(torch,device)
                if accelerator_rng is not None:state['accelerator_rng']=accelerator_rng
                torch.save(state,directory/'trainer.pt')
                atomic_json(directory/'g1-contract.json',dict(**manifest,training_step=initial_step+completed,completed_steps=completed,cancelled=(out/'cancel').exists()))
                atomic_json(directory/'dataset-stats.json',stats)
            return publish_checkpoint(out,relative,save,training_step=initial_step+completed,final=final)
        milestones=checkpoint_steps(steps,int(config.get('checkpoint_count',2)))
        policy.train(); metrics=[]; start=time.monotonic()
        from vision_cache import cached_images
        # Full-workflow throughput is measured separately from the verified
        # mathematical equivalence. Keep this optimization explicit until then.
        cache=cached_images(policy,budget_mib=config.get('vision_cache_mib',0))
        try:
            with cache:
                for step in range(steps):
                    if (out/'cancel').exists(): break
                    optimizer.zero_grad(set_to_none=True)
                    loss=backward_microbatches(policy,pre,sampler,rng,policy.config.chunk_size,batch_size,microbatch_size,sampling_strategy)
                    norm=torch.nn.utils.clip_grad_norm_(policy.parameters(),preset.grad_clip_norm,error_if_nonfinite=True); optimizer.step()
                    current_lr=float(optimizer.param_groups[0]['lr'])
                    if scheduler is not None:scheduler.step()
                    record=dict(step=step+1,lifetime_step=initial_step+step+1,loss=loss,learning_rate=current_lr,gradient_norm=float(norm),elapsed=time.monotonic()-start,
                                batch_size=batch_size,microbatch_size=microbatch_size,samples=(step+1)*batch_size,requested_samples=steps*batch_size,
                                training_batch_implementation=BATCH_IMPLEMENTATION,loss_reduction=LOSS_REDUCTION,label_preparation=LABEL_PREPARATION)
                    if step==0 or (step+1)%20==0:record['vision_cache']=cache.stats()
                    metrics.append(record); atomic_json(out/'progress.json',dict(phase='training',total=steps,**record))
                    with (out/'metrics.jsonl').open('a',encoding='utf-8') as log:log.write(json.dumps(record,allow_nan=False)+'\n')
                    print(json.dumps(record),flush=True)
                    if step+1 in milestones:save_checkpoint(f'checkpoints/step-{initial_step+step+1:09d}',step+1)
        finally:atomic_json(out/'vision-cache.json',cache.stats())
        directory=save_checkpoint('policy',len(metrics),final=True)
        atomic_json(out/'metrics.json',metrics)
        atomic_json(out/'training-summary.json',dict(requested_steps=steps,completed_steps=len(metrics),training_step=initial_step+len(metrics),checkpoint=str(directory),cancelled=(out/'cancel').exists(),execution=execution,
                                                   batch_size=batch_size,microbatch_size=microbatch_size,samples=len(metrics)*batch_size,
                                                   requested_samples=steps*batch_size,training_batch_implementation=BATCH_IMPLEMENTATION,
                                                   loss_reduction=LOSS_REDUCTION,label_preparation=LABEL_PREPARATION))
        if (out/'cancel').exists():
            atomic_json(out/'progress.json',dict(phase='cancelled',step=len(metrics),total=steps));return
    policy.eval()
    # Held-out flow loss checks data/model plumbing, not task success.
    losses=[]
    with torch.inference_mode():
        for _ in range(min(8,sum(len(e[2]) for e in heldout))):
            if (out/'cancel').exists():break
            loss,_=policy(pre(sample(heldout,rng,policy.config.chunk_size,label_source)))
            if not torch.isfinite(loss):raise RuntimeError('Non-finite held-out loss')
            losses.append(float(loss))
        validation_loss=float(np.mean(losses)) if losses else None
    if (out/'cancel').exists():atomic_json(out/'progress.json',dict(phase='cancelled'));return
    atomic_json(out/'model-evaluation.json',dict(validation_loss=validation_loss,heldout_episodes=validation['validation'],smoke_only=validation['smoke_only']))
    # Save a real image + language conditioned model action even in a training smoke run.
    value=sample(heldout or training,rng,policy.config.chunk_size,label_source); value.pop('action'); value.pop('action_is_pad')
    policy.reset()
    with torch.inference_mode(): action=post(policy.select_action(pre(value))).cpu().numpy().reshape(-1)
    if action.shape!=(len(robot['action_names']),) or not np.isfinite(action).all():raise RuntimeError('Policy returned invalid action evidence')
    atomic_json(out/'inference.json',dict(contract=CONTRACT,instruction=value['task'],image_inputs=list(CAMERAS),
        action_names=robot['action_names'],robot_profile_id=robot['profile_id'],robot_contract=robot,action=action.tolist(),model_sha256=validation['model_sha256'],
        evidence='Actual SmolVLA image/language/state inference. Not an assertion of task success.'))
    if config['kind']=='vla_test': rollout(config,store,policy,pre,post,manifest,**({'runtime_model':runtime_model} if runtime_model is not None else {}))
    elif config['kind']=='vla_train':atomic_json(out/'progress.json',dict(phase='completed',step=steps,total=steps))


def rollout(config, store, policy, pre, post, manifest,*,runtime_model=None):
    from robot_contracts import is_hand_e,validate_hand_e_operation
    hand_e=is_hand_e(manifest)
    if hand_e:
        operation=validate_hand_e_operation(config.get('operation_contract'),resolve_robot_contract(manifest))
        if runtime_model is None:raise ValueError('Hand-E rollout requires an explicitly selected runtime model; no factory inference is permitted')
        from robot_profiles import require_policy_profile
        require_policy_profile(UR3_HAND_E_ID)
    import torch
    from simulation import Simulation
    profile=normalize_observation_contract(manifest.get('observation_profile'))
    if hand_e:data_physics(manifest)
    else:require_physics_contract(manifest.get('physics_contract'),physics_contract())
    environment=normalize_environment_contract(manifest.get('environment_contract'))
    if normalize_environment_contract(manifest.get('task',{}).get('environment_contract'))!=environment:
        raise ValueError('VLA rollout task environment differs from its model contract')
    out=Path(config['output']); rng=np.random.default_rng(int(config.get('seed',42)))
    count=int(config.get('episodes',3)); results=[]
    if not 1<=count<=100: raise ValueError('VLA test episodes must be in 1..100')
    instruction=manifest['task']['instruction']; workflow=rollout_spec(manifest['task'],config.get('side'))
    condition=workflow['success']; reach=condition['kind']=='reach'; grasp=condition['kind']=='pick-place'
    automatic=reach or grasp;side=condition.get('side')
    timeout=float(condition['timeout_seconds']); max_steps=math.ceil(timeout/.1)
    if not automatic:max_steps=min(max_steps,int(config.get('smoke_steps',10)))
    variation=workflow['collection']['variation']; legacy='workflow' not in manifest['task']
    robot=resolve_robot_contract(manifest,verify_model=not hand_e)
    sim=Simulation(observation_profile=profile['id'],environment=operation['environment'] if hand_e else load_environment(environment['id']),
        robot_model=runtime_model if hand_e else model_for_profile(robot['profile_id']))
    try:
        if hand_e:
            from robot_contracts import hand_e_selected_scene,require_hand_e_scene
            scene=hand_e_selected_scene(sim);require_hand_e_scene(manifest,scene)
            if scene['operation_contract']!=operation:raise ValueError('Selected Hand-E runtime and batch operation differ')
        for index in range(count):
            if (out/'cancel').exists(): break
            policy.reset(); target=None;grasp_context=None;evaluator=None;assessment={}
            trial_seed=(int(config.get('seed',42))+index)%2**32
            trial_rng=rng if legacy else np.random.default_rng(trial_seed)
            if grasp:
                if hand_e:
                    from ur3_hand_e_grasp import setup_episode,HandEBlockEvaluator,PROTOCOL
                    grasp_context=setup_episode(sim,manifest['task'],seed=trial_seed,index=index)
                    evaluator=HandEBlockEvaluator(sim,manifest['task'],grasp_context)
                    PICK_PLACE_EVALUATION_PROTOCOL=PROTOCOL
                else:
                    from grasp_task import setup_episode,GraspEvaluator,PICK_PLACE_EVALUATION_PROTOCOL
                    grasp_context=setup_episode(sim,manifest['task'],seed=trial_seed,index=index)
                    evaluator=GraspEvaluator(manifest['task'],grasp_context)
                assessment=evaluator.update(sim,valid_action=True)
            else:sim.reset()
            if reach:
                target=np.array(sim.pose(side)['position'])+trial_rng.uniform(variation['target_offset_min_m'],variation['target_offset_max_m'])
                sim.target=dict(side=side,position=target.tolist())
            else:sim.target=None
            trajectory=[]; rejected=0; projected_count=0;projection_max_delta=0.;projection_max_fraction=0.;held=0.; success=False if automatic else None
            started=time.monotonic(); inference_ms=[]
            for step in range(max_steps):
                if (out/'cancel').exists(): break
                if grasp and assessment['done']:
                    success=assessment['success'];break
                value={'task':instruction,'observation.state':torch.tensor(sim.observation())}
                for i,name in enumerate(CAMERAS): value[f'observation.images.camera{i+1}']=torch.from_numpy(sim.render(name)).permute(2,0,1).float()/255.
                infer_started=time.monotonic()
                with torch.inference_mode(): action=post(policy.select_action(pre(value))).cpu().numpy().reshape(-1)
                inference_ms.append((time.monotonic()-infer_started)*1000)
                action_error=None;projection=None
                try:
                    from policy_actions import project_policy_action
                    projected=project_policy_action(action,robot_model=sim.robot_model);projection=projected['projection']
                    sim.apply_action(np.asarray(projected['action']))
                    projected_count+=int(projection['clipped'])
                    projection_max_delta=max(projection_max_delta,projection['max_abs_delta'])
                    projection_max_fraction=max(projection_max_fraction,projection['max_range_fraction'])
                except ValueError as error:rejected+=1;action_error=str(error) # Invalid model commands never reach the controller.
                dt=min(.1,max(0.,timeout-step*.1))
                if grasp:
                    # Commands remain 10 Hz, but geometry must be checked at
                    # every 20 ms control tick, including transient collisions.
                    remaining=dt
                    while remaining>1e-8:
                        tick=min(.02,remaining);sim.step(tick);remaining-=tick
                        assessment=evaluator.update(sim,valid_action=action_error is None)
                        if assessment['done']:break
                else:sim.step(dt)
                trajectory.append(dict(**sim.state(),policy_action=action.tolist() if np.isfinite(action).all() else None,
                                       valid_policy_action=action_error is None,action_error=action_error,action_projection=projection))
                if reach:
                    distance=float(np.linalg.norm(np.array(sim.pose(side)['position'])-target))
                    held=held+dt if distance<condition['tolerance_m'] and action_error is None else 0.
                    if action_error is None and distance<condition['tolerance_m'] and held+1e-9>=condition['hold_seconds']:
                        success=True;break
                elif grasp:
                    if assessment['done']:
                        success=assessment['success'];break
                if step%10==0:atomic_json(out/'progress.json',dict(phase='evaluation' if automatic else 'inference smoke',episodes=index,total=count,step=step+1,steps=max_steps))
            cancelled=(out/'cancel').exists()
            if grasp:
                assessment=evaluator.update(sim,valid_action=action_error is None if trajectory else True,force_score=True)
                if not cancelled:success=assessment['success'] if assessment['done'] else False
            distance=(float(np.linalg.norm(np.array(sim.pose(side)['position'])-target)) if reach else
                      assessment.get('distance_m') if grasp else None)
            result=dict(episode=index,seed=trial_seed if not legacy else int(config.get('seed',42)),rng_stream_index=index,
                        distance=distance,success=None if cancelled else success,requires_manual_review=not automatic,
                        rejected_actions=rejected,valid_actions=len(trajectory)-rejected,steps=len(trajectory),
                        action_projection_summary=dict(actions=len(trajectory)-rejected,projected_actions=projected_count,
                            projected_fraction=projected_count/(len(trajectory)-rejected) if len(trajectory)>rejected else 0.,
                            max_abs_delta=projection_max_delta,max_range_fraction=projection_max_fraction),
                        cancelled=cancelled,sim_seconds=float(sim.time),
                        wall_seconds=time.monotonic()-started,inference_ms_mean=float(np.mean(inference_ms)) if inference_ms else None)
            if reach:result.update(target=target.tolist(),tolerance_m=condition['tolerance_m'],held_seconds=held)
            if grasp:result.update(grasp=assessment,episode_context=grasp_context,control_source='smolvla-policy',evaluation_protocol=PICK_PLACE_EVALUATION_PROTOCOL,
                                   tolerance_m=condition['tolerance_m'],held_seconds=assessment.get('held_seconds',0.))
            results.append(result)
            atomic_json(out/f'rollout-{index:03d}.json',trajectory)
            Image.fromarray(sim.render()).save(out/f'rollout-{index:03d}.png')
            atomic_json(out/'progress.json',dict(phase='evaluation',episodes=index+1,total=count))
        scored=[r for r in results if r['success'] is not None];successes=sum(r['success'] for r in scored)
        atomic_json(out/'evaluation.json',dict(contract=CONTRACT,results=results,side=side,observation_profile=profile,physics_contract=manifest['physics_contract'],environment_contract=environment,
            evaluation_protocol=PICK_PLACE_EVALUATION_PROTOCOL if grasp else None,
            task_workflow=workflow,evaluation_kind='closed-loop-reach' if reach else 'closed-loop-pick-place' if grasp else 'inference-smoke',requires_manual_review=not automatic,
            success_definition=(f'Single-arm target reach: TCP distance < {condition["tolerance_m"]} m held for {condition["hold_seconds"]} simulation seconds within {timeout} s; not a general task benchmark'
                                if reach else f'Physical pick-place: verified bilateral-contact lift >= {condition["min_lift_m"]} m, placement error < {condition["tolerance_m"]} m, released/retracted and stable for {condition["hold_seconds"]} simulation seconds within {timeout} s'
                                if grasp else 'No automatic success evaluator for this task. Valid inference/actions are technical smoke evidence; review the actual task outcome manually.'),
            successes=successes if automatic else None,scored_episodes=len(scored),success_rate=successes/len(scored) if scored else None,
            success_rate_95_wilson=success_interval(successes,len(scored)) if automatic else None,
            dataset_release_id=manifest.get('dataset_release_id'),dataset_release_sha256=manifest.get('dataset_release_sha256'),
            inference_recipe=dict(action_label_source=manifest.get('action_label_source','slewed_command'),
                                  chunk_size=policy.config.chunk_size,n_action_steps=policy.config.n_action_steps,
                                  action_projection_schema='dorobot.policy-action-projection.v1')))
    finally: sim.close()
