"""Inference-only deployment packages. Import is data validation, never execution.

No Torch or Nexus GPU dependency is imported by the registry. The locomotion exporter
reads an existing trusted Nexus SB3 weights archive with weights_only=True;
deployment contains safetensors, never pickle, optimizer or Python source.
"""
from contextlib import contextmanager
from copy import deepcopy
from copy import deepcopy
import hashlib
import io
import json
import math
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import struct
import tempfile
from artifact_staging import create_publish_stage,discard_publish_stage
import threading
import time
import uuid
import zipfile
from native_ppo_profiles import PPO_RUNNERS,binding
from robot_contracts import is_hand_e,data_physics,validate_hand_e_operation
from physics_contract import physics_contract, normalize_physics_contract, require_physics_contract
from scene_profiles import observation_contract, normalize_observation_contract
from environment_catalog import normalize_environment_contract
from measurement_provenance import FIELD as MEASUREMENT_FIELD, provenance_from, require_provenance_match, validate_engine_provenance

SCHEMA='dorobot.task-package.v1'
REGISTRY_SCHEMA='dorobot.module-install.v1'
VLA='dorobot.g1-smolvla.v1'
LOCOMOTION='dorobot.g1-flat-locomotion.v2'
MAX_FILE=2*1024**3
MAX_TOTAL=4*1024**3
MAX_FILES=64
MAX_JSON=4*1024**2
CAMERAS=['head','left_wrist','right_wrist']
ACTION_NAMES=[f'{side}_{part}_joint' for side in ('left','right') for part in
              ('shoulder_pitch','shoulder_roll','shoulder_yaw','elbow','wrist_roll','wrist_pitch','wrist_yaw')]+['left_gripper','right_gripper']
RESERVED={'con','prn','aux','nul',*(f'com{i}' for i in range(1,10)),*(f'lpt{i}' for i in range(1,10))}
_locks={}
_locks_guard=threading.Lock()
ASSETS=Path(__file__).resolve().parents[2]/'data/g1_workbench'


def _identifier(value):
    if not isinstance(value,str) or not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_-]{0,79}',value) or value.casefold() in RESERVED:
        raise ValueError('Invalid package/module identifier')
    return value


def _text(value,name,limit):
    if not isinstance(value,str) or not value.strip() or len(value)>limit or '\x00' in value:
        raise ValueError(f'Invalid {name}')
    return value.strip()


def _relative(value):
    if not isinstance(value,str) or not value or len(value)>240 or '\\' in value or ':' in value:
        raise ValueError('Package path must be a portable relative POSIX path')
    parts=value.split('/')
    if any(p in ('','.','..') or p.endswith((' ','.')) or p.split('.')[0].casefold() in RESERVED
           or any(ord(c)<32 or c in '<>"|?*' for c in p) for p in parts):
        raise ValueError('Unsafe package path')
    if PurePosixPath(value).is_absolute():raise ValueError('Absolute package path')
    return value


def _pairs(items):
    result={}
    for key,value in items:
        if key in result:raise ValueError(f'Duplicate JSON field: {key}')
        result[key]=value
    return result


def _json_bytes(value):
    return (json.dumps(value,ensure_ascii=False,sort_keys=True,indent=2,allow_nan=False)+'\n').encode('utf-8')


def _loads(data):
    if len(data)>MAX_JSON:raise ValueError('JSON exceeds size limit')
    def invalid(value):raise ValueError(f'Nonfinite JSON: {value}')
    return json.loads(data,object_pairs_hook=_pairs,parse_constant=invalid)


def _read(path):
    if path.stat().st_size>MAX_JSON:raise ValueError('JSON exceeds size limit')
    return _loads(path.read_bytes())


def _atomic(path,value):
    pending=path.with_name(path.name+'.'+uuid.uuid4().hex+'.pending')
    try:
        pending.write_bytes(_json_bytes(value))
        for attempt in range(20):
            try:pending.replace(path);break
            except PermissionError:
                if attempt==19:raise
                time.sleep(.025)
    finally:pending.unlink(missing_ok=True)


def _hash(path):
    with path.open('rb') as stream:return hashlib.file_digest(stream,'sha256').hexdigest()


def _sha(value):
    if not isinstance(value,str) or not re.fullmatch('[0-9a-f]{64}',value):raise ValueError('Invalid SHA-256')
    return value


def _regular(path):
    try:info=path.lstat()
    except FileNotFoundError as error:raise ValueError(f'Expected a regular file: {path.name}') from error
    if not stat.S_ISREG(info.st_mode) or os.name=='nt' and info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise ValueError(f'Expected a regular file: {path.name}')
    if not 0<info.st_size<=MAX_FILE:raise ValueError('Payload file size outside bounds')


def _safe_tree(root):
    # Also used before removal so an added symlink/junction is never traversed.
    for path in root.rglob('*'):
        if path.is_symlink() or (hasattr(path,'is_junction') and path.is_junction()):raise ValueError('Linked module asset rejected')
        if not path.is_dir():_regular(path)


def _safetensors_header(path):
    _regular(path)
    with path.open('rb') as stream:
        length=stream.read(8)
        if len(length)!=8:raise ValueError('Invalid safetensors header')
        size=struct.unpack('<Q',length)[0]
        if not 2<=size<=MAX_JSON:raise ValueError('Safetensors header exceeds limit')
        header=_loads(stream.read(size))
    types={'F64':8,'F32':4,'F16':2,'BF16':2,'I64':8,'I32':4,'I16':2,'I8':1,'U8':1,'BOOL':1}
    ranges=[]
    for name,tensor in header.items():
        if name=='__metadata__':continue
        if not isinstance(tensor,dict) or tensor.get('dtype') not in types:raise ValueError('Unsupported safetensors dtype')
        shape=tensor.get('shape');offset=tensor.get('data_offsets')
        if not isinstance(shape,list) or len(shape)>8 or any(type(n)!=int or not 0<=n<=10**8 for n in shape):raise ValueError('Invalid tensor dimensions')
        if not isinstance(offset,list) or len(offset)!=2 or any(type(n)!=int for n in offset):raise ValueError('Invalid tensor offsets')
        if offset[0]<0 or offset[1]-offset[0]!=math.prod(shape)*types[tensor['dtype']]:raise ValueError('Invalid tensor byte count')
        ranges.append(tuple(offset))
    cursor=0
    for start,end in sorted(ranges):
        if start!=cursor:raise ValueError('Overlapping or incomplete tensor payload')
        cursor=end
    if not ranges or 8+size+cursor!=path.stat().st_size:raise ValueError('Incomplete safetensors file')
    return header


def _frozen_task(task):
    if not isinstance(task,dict):raise ValueError('Frozen task metadata required')
    result=dict(id=_identifier(task.get('id')),title=_text(task.get('title'),'task title',200),
                instruction=_text(task.get('instruction'),'task instruction',2000))
    if 'observation_profile' in task:result['observation_profile']=normalize_observation_contract(task['observation_profile'])
    if 'physics_contract' in task:
        value=task['physics_contract'];mode=value.get('base_mode','fixed') if isinstance(value,dict) else 'fixed'
        result['physics_contract']=normalize_physics_contract(value,mode)
    if 'environment_contract' in task:result['environment_contract']=normalize_environment_contract(task['environment_contract'])
    if 'workflow' in task:
        from task_workflows import normalize_workflow
        result['workflow']=normalize_workflow(task['workflow'],instruction=result['instruction'])
    if 'revision' in task:result['revision']=task['revision']
    if 'robot_contract' in task:
        from robot_contracts import resolve_robot_contract
        robot=resolve_robot_contract(task,verify_model=not is_hand_e(task))
        result.update(robot_profile_id=robot['profile_id'],robot_contract=robot)
        if is_hand_e(task):
            data_physics(task)
            if 'operation_contract' in task:result['operation_contract']=validate_hand_e_operation(task['operation_contract'],robot)
    return result


def _controller_parameters(value):
    if not isinstance(value,dict) or set(value)!={'joint_names','kp','kd','effort'}:raise ValueError('Missing native-PD controller parameters')
    names=value['joint_names']
    if (not isinstance(names,list) or len(names)!=33 or any(not isinstance(n,str) or not n or len(n)>200 for n in names)
            or len(set(names))!=33):raise ValueError('Invalid native-PD joint order')
    for key in ('kp','kd','effort'):
        values=value[key]
        if (not isinstance(values,list) or len(values)!=33 or any(type(v) not in (int,float) or not math.isfinite(v)
                or v<0 or (key=='effort' and v==0) for v in values)):
            raise ValueError('Invalid native-PD gains/effort limits')
    return value


def _validate_contract(contract,runner):
    if runner in PPO_RUNNERS:
        validate_metadata=binding(runner).core('contract').validate_metadata
        validate_metadata(contract)
        return
    if runner=='zealot-g1-reference25':
        from zealot_contract import validate_metadata
        validate_metadata(contract)
        return
    if MEASUREMENT_FIELD in contract:provenance_from(contract)
    if 'physics_engine' in contract:validate_engine_provenance(contract['physics_engine'])
    _sha(contract.get('model_sha256'))
    environment=normalize_environment_contract(contract.get('environment_contract'))
    if runner=='smolvla':
        from robot_contracts import resolve_robot_contract,require_robot_match
        robot=resolve_robot_contract(contract,verify_model=not is_hand_e(contract))
        contract[MEASUREMENT_FIELD]=provenance_from(contract)
        if contract.get('action_label_source','slewed_command') not in ('slewed_command','requested_target'):
            raise ValueError('Unsupported SmolVLA action label semantics')
        if is_hand_e(contract):
            data_physics(contract)
            if 'operation_contract' in contract:validate_hand_e_operation(contract['operation_contract'],robot)
        else:require_physics_contract(contract.get('physics_contract'),physics_contract())
        profile=normalize_observation_contract(contract.get('observation_profile'))
        from scene_profiles import SENSOR_PROFILES
        if profile['id'] not in SENSOR_PROFILES:raise ValueError('VLA camera observation profile is not supported by the Nexus renderer')
        from scene_profiles import is_rgbd_sensor_profile
        if is_hand_e(contract) and not is_rgbd_sensor_profile(profile):raise ValueError('Hand-E deployment requires registered RGB-D v2/v3')
        if contract.get('schema')!=VLA or contract.get('action_names')!=robot['action_names'] or contract.get('cameras')!=CAMERAS or contract.get('fps')!=10:
            raise ValueError('Unsupported SmolVLA model/action/camera contract')
        task=_frozen_task(contract.get('task'))
        require_robot_match(task,contract,verify_model=not is_hand_e(contract))
        if is_hand_e(contract):
            from hand_e_adapters import validate_policy_task
            validate_policy_task(task)
            if contract.get('operation_contract') is not None and task.get('operation_contract') is not None and contract['operation_contract']!=task['operation_contract']:
                raise ValueError('Hand-E task/model operation contracts differ')
        if normalize_environment_contract(task.get('environment_contract'))!=environment:
            raise ValueError('Frozen task environment differs from the VLA model')
        require_physics_contract(task.get('physics_contract'),contract['physics_contract'])
        if normalize_observation_contract(task.get('observation_profile'))!=profile:raise ValueError('Frozen task observation profile differs from the model')
    elif runner=='g1-locomotion':
        require_physics_contract(contract.get('physics_contract'),physics_contract('floating'),'floating')
        if contract.get('contract')!=LOCOMOTION or contract.get('observation_dim')!=395 or contract.get('actions') not in (12,18):
            raise ValueError('Unsupported locomotion policy contract')
        _sha(contract.get('assets_sha256'))
        _controller_parameters(contract.get('controller_parameters'))
        task=contract.get('task',{})
        if task.get('actions')!=contract['actions'] or task.get('upper_feedback') not in ('actual','targets') or task.get('dt')!=.02 or task.get('timestep')!=.0025:
            raise ValueError('Unsupported locomotion observation/control configuration')
    else:raise ValueError('Unknown runner; packages cannot supply executable plugins')


def _schemas(runner,contract):
    if runner in PPO_RUNNERS:
        return dict(shape=[binding(runner).actor_width],dtype='float32',history='one native proprioceptive frame'),dict(shape=[12],dtype='float32',kind='reference-action leg PD residual')
    if runner=='zealot-g1-reference25':
        return dict(shape=[395],dtype='float32',history='source 79 fields x 5'),dict(shape=[12],dtype='float32',kind='source explicit-force leg PD')
    if runner=='smolvla':
        from robot_contracts import action_names,camera_shapes
        names=action_names(contract);shapes=camera_shapes(contract)
        image_schema={'cameras':CAMERAS,'shape':[3,480,640],'dtype':'uint8'}
        if set(shapes.values())!={(480,640)}:image_schema=dict(cameras=CAMERAS,shapes={name:[3,*shape] for name,shape in shapes.items()},dtype='uint8')
        return dict(state={'shape':[len(names)],'dtype':'float32'},images=image_schema,instruction='frozen task instruction'),dict(shape=[len(names)],names=names,kind='joint_position_and_gripper')
    return dict(shape=[395],dtype='float32',history='79 fields x 5 oldest-to-newest'),dict(shape=[contract['actions']],dtype='float32',kind='leg_pd_and_optional_arm_residual',clip=[-20.,20.])


def _requirements(runner):
    if runner in PPO_RUNNERS:
        native=binding(runner).core('contract');reference_identity=native.reference_identity;WORKER_PROTOCOL=native.WORKER_PROTOCOL
        return dict(python='3.12',packages={'numpy':'2.2.6','safetensors':'0.6.2'},
            native_runtime=dict(protocol=WORKER_PROTOCOL,reference=reference_identity()),
            install_automatically=False,execute_package_code=False,inference_devices=['auto','cpu'],external_assets={})
    if runner=='zealot-g1-reference25':
        from zealot_contract import reference_identity
        return dict(python='3.12',packages={'numpy':'2.2.6','safetensors':'0.6.2'},
            native_runtime=dict(protocol='dorobot.zealot-worker.v1',reference=reference_identity()),
            install_automatically=False,execute_package_code=False,inference_devices=['auto','cpu'],
            external_assets={})
    return dict(python='3.12',packages=({'lerobot':'0.6.0','torch':'2.9.1','transformers':'5.5.4'} if runner=='smolvla' else {'numpy':'2.2.6','safetensors':'0.6.2'}),
                native_runtime=dict(protocol='dorobot.nexus-sim.v1',engine='dimforge.nexus',version='0.7.0',upstream_revision='c94e14bd1a8a20408a1fb159364b57a5347c0198'),
                install_automatically=False,execute_package_code=False,inference_devices=['cpu'] if runner=='g1-locomotion' else ['cpu','cuda','mps'],
                external_assets=({'config_tokenizer':'HuggingFaceTB/SmolVLM2-500M-Video-Instruct','revision':'4cde9d208e19519c36917aa170fffc7e381aa0ad','first_use_may_download':True} if runner=='smolvla' else {}))


def _known_requirements(runner):
    current=_requirements(runner)
    if runner in ('zealot-g1-reference25',*PPO_RUNNERS):return (current,)
    # Historical, declarative dependency metadata is accepted exactly as
    # exported. Loading it never installs or executes the old Python wheel.
    previous=deepcopy(current)
    previous.pop('native_runtime')
    previous['packages']['nexus3d']='0.3.0'
    return current,previous


def _validate_stats(stats,dimension=16):
    for key in ('observation.state','action'):
        fields=stats.get(key,{})
        for field in ('mean','std'):
            values=fields.get(field)
            if not isinstance(values,list) or len(values)!=dimension or any(type(v) not in (int,float) or not math.isfinite(v) or (field=='std' and v<=0) for v in values):
                raise ValueError('Invalid model normalization statistics')


def _validate_vla_config(config,contract=None):
    if config.get('type')!='smolvla' or config.get('auto_map') or config.get('trust_remote_code'):
        raise ValueError('Unsupported model configuration')
    features=config.get('input_features',{})
    from robot_contracts import action_names,camera_shapes
    identity=contract or {};names=action_names(identity);shapes=camera_shapes(identity)
    expected={'observation.state':[len(names)],**{f'observation.images.camera{i+1}':[3,*shapes[name]] for i,name in enumerate(CAMERAS)}}
    if set(features)!=set(expected) or any(features[k].get('shape')!=shape for k,shape in expected.items()):
        raise ValueError('Unsupported SmolVLA input dimensions')
    if config.get('output_features',{}).get('action',{}).get('shape')!=[len(names)]:raise ValueError('Unsupported SmolVLA output dimensions')


def _actor_shapes(actions):
    values={'mean':(395,),'std':(395,)}
    for index,(a,b) in enumerate(zip([395,256,256,128],[256,256,128,actions])):
        values[f'w{index}']=(b,a);values[f'b{index}']=(b,)
    return values


def _export_actor(source,target,actions):
    import torch
    from safetensors.torch import save_file
    with zipfile.ZipFile(source) as archive:
        items=[info for info in archive.infolist() if info.filename=='policy.pth']
        if len(items)!=1 or items[0].file_size>64*1024**2:raise ValueError('Invalid Nexus PPO weights archive')
        weights=torch.load(io.BytesIO(archive.read(items[0])),map_location='cpu',weights_only=True)
    mapping={'mean':'features_extractor.mean','std':'features_extractor.std'}
    for i in range(4):
        prefix=f'mlp_extractor.policy_net.{2*i}' if i<3 else 'action_net'
        mapping[f'w{i}']=prefix+'.weight';mapping[f'b{i}']=prefix+'.bias'
    selected={}
    for key,shape in _actor_shapes(actions).items():
        value=weights.get(mapping[key])
        if not isinstance(value,torch.Tensor) or tuple(value.shape)!=shape or not torch.isfinite(value).all():raise ValueError(f'Invalid actor tensor {key}')
        selected[key]=value.detach().float().contiguous().clone()
    if not (selected['std']>0).all():raise ValueError('Invalid actor normalization')
    save_file(selected,str(target))


def _validate_payload(directory,manifest):
    if manifest['runner'] in PPO_RUNNERS:
        from zealot_walk23_package import validate_payload
        return validate_payload(directory,manifest)
    if manifest['runner']=='zealot-g1-reference25':
        from zealot_package import validate_payload
        return validate_payload(directory,manifest)
    runner=manifest['runner'];contract_path=directory/manifest['model']['contract_relative']
    contract=_read(contract_path);_validate_contract(contract,runner)
    if _hash(contract_path)!=manifest['model']['contract_sha256'] or contract['model_sha256']!=manifest['model']['scene_sha256']:
        raise ValueError('Model contract hash/scene mismatch')
    mode='fixed' if runner=='smolvla' else 'floating'
    environment=normalize_environment_contract(contract.get('environment_contract'))
    if (normalize_environment_contract(manifest.get('environment_contract'))!=environment
            or normalize_environment_contract(manifest['model'].get('environment_contract'))!=environment):
        raise ValueError('Package manifest environment differs from model')
    if runner=='smolvla' and normalize_environment_contract(manifest['task'].get('environment_contract'))!=environment:
        raise ValueError('Package task environment differs from model')
    require_physics_contract(manifest['model'].get('physics_contract'),contract['physics_contract'],mode)
    if runner=='smolvla' and normalize_observation_contract(manifest['model'].get('observation_profile'))!=contract['observation_profile']:
        raise ValueError('Package manifest observation profile differs from model')
    if runner=='smolvla':
        require_provenance_match(provenance_from(manifest['model']),provenance_from(contract))
    if 'physics_engine' in manifest['model']:
        declared=validate_engine_provenance(manifest['model']['physics_engine'])
        if declared!=contract.get('physics_engine'):raise ValueError('Package training-engine measurement provenance differs from model')
    if runner=='g1-locomotion' and manifest['model'].get('controller_parameters')!=contract['controller_parameters']:
        raise ValueError('Package manifest native-PD parameters differ from model')
    # Metadata/asset hashing only. model_contract does not create a Nexus device.
    from nexus_model import model_contract
    if runner=='smolvla':
        from robot_contracts import resolve_robot_contract
        robot=resolve_robot_contract(contract,verify_model=not is_hand_e(contract))
        scene,scene_digest=robot['model_contract'],robot['model_sha256']
    else:scene,scene_digest=model_contract('floating')
    if scene_digest!=contract['model_sha256']:raise ValueError('Package model scene differs from this Nexus G1 assembly')
    if runner=='g1-locomotion':
        digest=hashlib.sha256(json.dumps(scene['assets'],sort_keys=True,separators=(',',':')).encode()).hexdigest()
        if digest!=contract['assets_sha256']:raise ValueError('Package assets differ from this Nexus G1 assembly')
    if manifest['model']['contract_schema']!=(VLA if runner=='smolvla' else LOCOMOTION):raise ValueError('Model schema mismatch')
    inputs,outputs=_schemas(runner,contract)
    if manifest['input_schema']!=inputs or manifest['output_schema']!=outputs or manifest['requirements'] not in _known_requirements(runner):
        raise ValueError('Package runner inputs/outputs/requirements were changed')
    if runner=='smolvla':
        manifest_task=deepcopy(manifest['task'])
        if 'physics_contract' in manifest_task:
            manifest_task['physics_contract']=normalize_physics_contract(manifest_task['physics_contract'])
        if _frozen_task(contract['task'])!=manifest_task:raise ValueError('Frozen task differs from model')
        config=_read(directory/'model/config.json')
        _validate_vla_config(config,contract)
        _validate_stats(_read(directory/'model/dataset-stats.json'),len(contract['action_names']))
        _safetensors_header(directory/'model/model.safetensors')
    else:
        header=_safetensors_header(directory/'model/actor.safetensors')
        shapes=_actor_shapes(contract['actions'])
        if set(header)-{'__metadata__'}!=set(shapes) or any(header[k]['shape']!=list(shape) or header[k]['dtype']!='F32' for k,shape in shapes.items()):
            raise ValueError('Unsupported portable actor architecture')
    return contract


def _manifest(value):
    if not isinstance(value,dict) or value.get('schema')!=SCHEMA:raise ValueError('Unsupported task package schema')
    if MEASUREMENT_FIELD in value:raise ValueError('Package measurement provenance must be under model, not the package root')
    _identifier(value.get('id'));_text(value.get('title'),'title',200);_text(value.get('description'),'description',2000)
    version=value.get('version')
    if not isinstance(version,str) or not re.fullmatch('[A-Za-z0-9][A-Za-z0-9_.-]{0,63}',version):raise ValueError('Invalid package version')
    _frozen_task(value.get('task'))
    normalize_environment_contract(value.get('environment_contract'))
    runner=value.get('runner')
    if runner not in ('smolvla','g1-locomotion','zealot-g1-reference25',*PPO_RUNNERS):raise ValueError('Unsupported runner')
    if value.get('capability')!=('task' if runner=='smolvla' else 'locomotion'):raise ValueError('Capability/runner mismatch')
    expected={'model/config.json','model/dataset-stats.json','model/g1-contract.json','model/model.safetensors'} if runner=='smolvla' else {'model/policy.json','model/actor.safetensors'}
    if runner in ('zealot-g1-reference25',*PPO_RUNNERS):expected={'model/policy.json','model/policy.safetensors'}
    checkpoint='model/policy.safetensors' if runner in ('zealot-g1-reference25',*PPO_RUNNERS) else 'model' if runner=='smolvla' else 'model/actor.safetensors'
    if value.get('checkpoint_relative')!=checkpoint:raise ValueError('Invalid checkpoint location')
    model=value.get('model',{})
    if MEASUREMENT_FIELD in model:provenance_from(model)
    if 'physics_engine' in model:validate_engine_provenance(model['physics_engine'])
    if model.get('contract_relative')!=('model/g1-contract.json' if runner=='smolvla' else 'model/policy.json'):raise ValueError('Invalid model contract location')
    _sha(model.get('scene_sha256'));_sha(model.get('contract_sha256'))
    files=value.get('files')
    if not isinstance(files,list) or not 1<=len(files)<=MAX_FILES:raise ValueError('Invalid payload manifest')
    names=set();total=0
    for item in files:
        name=_relative(item['path'])
        if name.casefold() in names:raise ValueError('Duplicate package payload')
        names.add(name.casefold());_sha(item.get('sha256'))
        size=item.get('bytes')
        if type(size)!=int or not 0<size<=MAX_FILE:raise ValueError('Invalid payload size')
        total+=size
    if total>MAX_TOTAL or names!=expected:raise ValueError('Unexpected files or excessive package size')
    return value


def export_task_package(config):
    """Write <output>/task-package.zip and export.json; return artifact report."""
    source=Path(config['checkpoint']).expanduser()
    if source.is_symlink():raise ValueError('Linked checkpoint rejected')
    source=source.resolve(strict=True)
    if source.is_file() and source.suffix=='.safetensors':
        from native_profiles import checkpoint_contract,WALK23
        module,_=checkpoint_contract(source)
        if module.RUNNER in PPO_RUNNERS:
            from zealot_walk23_package import export_package
            if config.get('profile',module.RUNNER)!=module.RUNNER:raise ValueError('Package profile differs from selected native model')
            return export_package(dict(config,profile=module.RUNNER),source)
        else:
            from zealot_package import export_package
        return export_package(config,source)
    output=Path(config['output']).resolve();output.mkdir(parents=True,exist_ok=True)
    def progress(phase,step=0,total=1):
        if (output/'cancel').exists():raise InterruptedError('Deployment export cancelled before publication')
        _atomic(output/'progress.json',dict(phase=phase,step=step,total=total))
    progress('preparing deployment package')
    package=output/'task-package.zip'
    if package.exists():raise ValueError('Deployment package already exists; use a new output directory')
    module_id=_identifier(config['id']);title=_text(config['title'],'title',200)
    description=_text(config.get('description',title),'description',2000)
    with tempfile.TemporaryDirectory(prefix='.package-',dir=output) as temporary:
        stage=Path(temporary);model=stage/'model';model.mkdir()
        if source.is_dir():
            for name in ('g1-contract.json','config.json','dataset-stats.json'):_regular(source/name)
            runner='smolvla';contract=_read(source/'g1-contract.json');_validate_contract(contract,runner)
            task=_frozen_task(contract['task'])
            for key in ('task','task_snapshot'):
                if key in config and _frozen_task(config[key])!=task:raise ValueError('Cannot relabel the model frozen task')
            for name in ('model.safetensors','dataset-stats.json'):
                progress('copying deployment model')
                _regular(source/name);shutil.copyfile(source/name,model/name)
            model_config=_read(source/'config.json')
            _validate_vla_config(model_config,contract)
            model_config.update(device='cpu',push_to_hub=False,pretrained_path=None,pretrained_revision=None,
                vlm_model_name='HuggingFaceTB/SmolVLM2-500M-Video-Instruct',load_vlm_weights=False,compile_model=False)
            _atomic(model/'config.json',model_config)
            contract={k:contract[k] for k in ('schema','model_sha256','action_names','cameras','fps','training_step','dataset_sha256','physics_contract','observation_profile','environment_contract','robot_profile_id','robot_contract','action_label_source','training_recipe','seed','requested_seed','operation_contract',MEASUREMENT_FIELD) if k in contract};contract['task']=task
            contract_relative='model/g1-contract.json';checkpoint='model'
        elif source.suffix=='.zip':
            runner='g1-locomotion';_regular(source);_regular(source.with_suffix('.json'));contract=_read(source.with_suffix('.json'));_validate_contract(contract,runner)
            task=_frozen_task(config.get('task',dict(id=config.get('task_id',module_id),title=title,instruction=description)))
            _export_actor(source,model/'actor.safetensors',contract['actions'])
            contract={k:contract[k] for k in ('contract','model_sha256','assets_sha256','task','actions','observation_dim','normalization','training_step','physics_contract','physics_engine','controller_parameters','reward_semantics','self_contacts','source','environment_contract') if k in contract}
            contract_relative='model/policy.json';checkpoint='model/actor.safetensors'
        else:raise ValueError('Only a SmolVLA model directory or Nexus locomotion ZIP can be deployed')
        contract['environment_contract']=normalize_environment_contract(contract.get('environment_contract'))
        _atomic(stage/contract_relative,contract)
        inputs,outputs=_schemas(runner,contract)
        manifest=dict(schema=SCHEMA,id=module_id,version=config.get('version','1.0.0'),title=title,description=description,
            capability='task' if runner=='smolvla' else 'locomotion',runner=runner,task=task,checkpoint_relative=checkpoint,
            model=dict(contract_schema=VLA if runner=='smolvla' else LOCOMOTION,scene_sha256=contract['model_sha256'],contract_relative=contract_relative,contract_sha256=_hash(stage/contract_relative)),
            input_schema=inputs,output_schema=outputs,requirements=_requirements(runner),files=[])
        manifest['model']['physics_contract']=contract['physics_contract']
        if runner=='smolvla':manifest['model'][MEASUREMENT_FIELD]=provenance_from(contract)
        elif 'physics_engine' in contract:manifest['model']['physics_engine']=validate_engine_provenance(contract['physics_engine'])
        manifest['environment_contract']=contract['environment_contract']
        manifest['model']['environment_contract']=contract['environment_contract']
        manifest['model']['observation_profile' if runner=='smolvla' else 'controller_parameters']=contract['observation_profile' if runner=='smolvla' else 'controller_parameters']
        for path in sorted(model.iterdir()):
            progress('verifying deployment model')
            manifest['files'].append(dict(path=path.relative_to(stage).as_posix(),bytes=path.stat().st_size,sha256=_hash(path)))
        _manifest(manifest);_validate_payload(stage,manifest);_atomic(stage/'manifest.json',manifest)
        pending=output/('.package-'+uuid.uuid4().hex+'.pending')
        try:
            with zipfile.ZipFile(pending,'w',compression=zipfile.ZIP_STORED,allowZip64=True) as archive:
                archive.write(stage/'manifest.json','manifest.json')
                for index,item in enumerate(manifest['files']):
                    progress('packing deployment model',index,len(manifest['files']))
                    archive.write(stage/item['path'],item['path'])
            progress('publishing deployment package')
            pending.rename(package)
        finally:pending.unlink(missing_ok=True)
    report=dict(schema=SCHEMA,id=module_id,version=manifest['version'],runner=runner,package=str(package),
                filename=package.name,bytes=package.stat().st_size,sha256=_hash(package),manifest=manifest)
    _atomic(output/'export.json',report)
    _atomic(output/'progress.json',dict(phase='completed',step=len(manifest['files']),total=len(manifest['files'])))
    return report


def _task_side(task):
    side=task.get('workflow',{}).get('success',{}).get('side')
    if side in ('left','right'):return side
    instruction=task.get('instruction','').lower()
    left=bool(re.search(r'\bleft\b',instruction)) or '左' in instruction
    right=bool(re.search(r'\bright\b',instruction)) or '右' in instruction
    return 'right' if right and not left else 'left' if left and not right else None


def _configuration(config,base=None,runner=None,task=None):
    if not isinstance(config,dict) or set(config)-{'device','side','timeout_seconds','command'}:raise ValueError('Only device, side, timeout_seconds and locomotion command can be configured')
    value=dict(base or {'device':'auto','side':'left','timeout_seconds':30.});value.update(config)
    if value['device'] not in ('auto','cpu','cuda','mps') or value['side'] not in ('left','right'):raise ValueError('Invalid module device/side')
    if runner=='g1-locomotion' and value['device'] not in ('auto','cpu'):raise ValueError('The small portable locomotion actor uses CPU inference; choose auto or cpu')
    if 'command' in value:
        command=value['command']
        if runner not in ('g1-locomotion','zealot-g1-reference25',*PPO_RUNNERS) or not isinstance(command,list) or len(command)!=3 or any(type(v) not in (int,float) or not math.isfinite(v) or abs(v)>1 for v in command):
            raise ValueError('Locomotion command requires finite [forward m/s, lateral m/s, yaw rad/s] within -1..1')
        value['command']=[float(v) for v in command]
    if runner in ('zealot-g1-reference25',*PPO_RUNNERS) and value['device'] not in ('auto','cpu'):
        raise ValueError('The native reference actor runs on CPU with WebGPU physics; choose auto or cpu')
    if runner in PPO_RUNNERS:
        from native_profiles import validate_command
        value['command']=validate_command(value.get('command'),runner)
    expected=_task_side(task or {}) if runner=='smolvla' else None
    if expected is not None and value['side']!=expected:raise ValueError(f'Frozen task requires the {expected} side; opposite-side execution is not allowed')
    timeout=value['timeout_seconds']
    if type(timeout) not in (int,float) or not math.isfinite(timeout) or not 1<=timeout<=300:raise ValueError('timeout_seconds must be within 1..300')
    return value


class ModuleRegistry:
    """Root is the modules directory itself, e.g. workbench-data/modules.

    list() reads metadata only. resolve() requires enabled and hashes all payloads.
    Import/export and resolve belong on a worker thread, never the UI event loop.
    """
    def __init__(self,root):
        self.root=Path(root).resolve();self.root.mkdir(parents=True,exist_ok=True)
        with _locks_guard:self._lock=_locks.setdefault(str(self.root),threading.RLock())

    @contextmanager
    def _mutation(self):
        with self._lock:
            # OS lock releases after a crash, unlike a persistent PID sentinel.
            with (self.root/'.registry.lock').open('a+b') as stream:
                stream.seek(0);stream.write(b'0');stream.flush();stream.seek(0)
                try:
                    if os.name=='nt':
                        import msvcrt
                        msvcrt.locking(stream.fileno(),msvcrt.LK_NBLCK,1)
                    else:
                        import fcntl
                        fcntl.flock(stream.fileno(),fcntl.LOCK_EX|fcntl.LOCK_NB)
                except OSError as error:raise ValueError('Module registry is busy; retry after the current operation') from error
                try:yield
                finally:
                    if os.name=='nt':stream.seek(0);msvcrt.locking(stream.fileno(),msvcrt.LK_UNLCK,1)
                    else:fcntl.flock(stream.fileno(),fcntl.LOCK_UN)

    def _directory(self,module_id):
        path=self.root/_identifier(module_id)
        if path.is_symlink() or (hasattr(path,'is_junction') and path.is_junction()) or path.resolve().parent!=self.root:
            raise ValueError('Module path escaped registry')
        return path

    def _entry(self,module_id,verify=False):
        directory=self._directory(module_id)
        _regular(directory/'module.json');_regular(directory/'manifest.json')
        install=_read(directory/'module.json');manifest=_manifest(_read(directory/'manifest.json'))
        if install.get('schema')!=REGISTRY_SCHEMA or install.get('id')!=module_id or manifest['id']!=module_id or install.get('manifest_sha256')!=_hash(directory/'manifest.json'):
            raise ValueError('Module ownership/manifest integrity mismatch')
        if type(install.get('enabled'))!=bool:raise ValueError('Invalid enabled state')
        config=_configuration(install['config'],runner=manifest['runner'],task=manifest['task'])
        if verify:
            _safe_tree(directory)
            expected={item['path'] for item in manifest['files']}|{'manifest.json','module.json'}
            actual={p.relative_to(directory).as_posix() for p in directory.rglob('*') if p.is_file()}
            if actual!=expected:raise ValueError('Unexpected module assets')
            for item in manifest['files']:
                path=directory/item['path'];_regular(path)
                if path.stat().st_size!=item['bytes'] or _hash(path)!=item['sha256']:raise ValueError('Module payload integrity mismatch')
            _validate_payload(directory,manifest)
        return dict(id=module_id,title=manifest['title'],description=manifest['description'],version=manifest['version'],
            runner=manifest['runner'],capability=manifest['capability'],enabled=install['enabled'],config=config,
            manifest=manifest,checkpoint=str(directory/manifest['checkpoint_relative']))

    def list(self,scan=None):
        with self._lock:
            if scan is not None:
                def collection(root):
                    entries=[]
                    for folder in scan.children(root,folders=True):
                        fallback=dict(id=folder.name,title=folder.name,description='Unavailable imported module',
                            config={},manifest=None,checkpoint=None,runner=None,version=None,
                            can_quarantine=bool(re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_-]{0,79}',folder.name)))
                        entries+=scan.rows('modules',folder,lambda:[self._entry(folder.name)],identifier=folder.name,fallback=fallback)
                    return entries
                return scan.collection('module_registry',self.root,collection)
            entries=[]
            for directory in sorted(self.root.iterdir()):
                if directory.name.startswith('.') or not directory.is_dir():continue
                try:entries.append(self._entry(directory.name))
                except (ValueError,OSError,KeyError,TypeError) as error:
                    entries.append(dict(id=directory.name,title=directory.name,description='Invalid imported module',enabled=False,
                        config={},manifest=None,checkpoint=None,runner=None,version=None,error=str(error),
                        can_quarantine=bool(re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_-]{0,79}',directory.name))))
            return entries

    def quarantine(self,module_id):
        """Move an unreadable/corrupt import aside without deleting any of its files."""
        with self._mutation():
            directory=self._directory(module_id)
            if not directory.is_dir():raise ValueError('Imported module does not exist')
            try:self._entry(module_id)
            except (ValueError,OSError,KeyError,TypeError):
                pass
            else:raise ValueError('Valid modules use the normal remove operation')
            for path in [directory,*directory.rglob('*')]:
                if path.is_symlink() or (hasattr(path,'is_junction') and path.is_junction()):
                    raise ValueError('Linked module asset rejected')
            archive=self.root/'.quarantine'
            if archive.is_symlink() or (hasattr(archive,'is_junction') and archive.is_junction()):
                raise ValueError('Linked quarantine directory rejected')
            archive.mkdir(exist_ok=True)
            if archive.resolve().parent!=self.root:raise ValueError('Quarantine escaped registry')
            destination=archive/(module_id+'-'+uuid.uuid4().hex)
            directory.rename(destination)
            return dict(id=module_id,quarantined=True,directory=str(destination),
                        message='Invalid import preserved in quarantine; source package and training data unchanged')

    def import_package(self,path):
        source=Path(path).resolve(strict=True);_regular(source)
        if source.stat().st_size>MAX_TOTAL:raise ValueError('Package archive exceeds limit')
        # Expensive checks/copy happen before the short publication lock. list()
        # continues to read the previous complete registry during a large import.
        stage=create_publish_stage(self.root,prefix='.import-')
        try:
            with zipfile.ZipFile(source) as archive:
                infos=archive.infolist()
                if not 2<=len(infos)<=MAX_FILES+1 or sum(i.file_size for i in infos)>MAX_TOTAL:raise ValueError('Package size/file-count limit exceeded')
                names=set()
                for info in infos:
                    name=_relative(info.filename)
                    if name.casefold() in names:raise ValueError('Duplicate archive member')
                    names.add(name.casefold())
                    mode=(info.external_attr>>16)&0xffff
                    if info.is_dir() or stat.S_ISLNK(mode) or stat.S_IFMT(mode) not in (0,stat.S_IFREG) or info.flag_bits&1:
                        raise ValueError('Linked/special/encrypted archive entry rejected')
                    if not 0<info.file_size<=MAX_FILE:raise ValueError('Archive member size exceeds limit')
                if 'manifest.json' not in names:raise ValueError('Missing package manifest')
                info=archive.getinfo('manifest.json')
                if info.file_size>MAX_JSON:raise ValueError('Package manifest exceeds limit')
                manifest=_manifest(_loads(archive.read(info)))
                expected={item['path'] for item in manifest['files']}|{'manifest.json'}
                if {i.filename for i in infos}!=expected:raise ValueError('Archive files differ from manifest')
                for item in manifest['files']:
                    info=archive.getinfo(item['path'])
                    if info.file_size!=item['bytes']:raise ValueError('Manifest size mismatch')
                    destination=stage/item['path'];destination.parent.mkdir(parents=True,exist_ok=True)
                    digest=hashlib.sha256();size=0
                    with archive.open(info) as reader,destination.open('xb') as writer:
                        while chunk:=reader.read(1024**2):
                            size+=len(chunk)
                            if size>item['bytes']:raise ValueError('Expanded payload exceeds manifest size')
                            digest.update(chunk);writer.write(chunk)
                    if size!=item['bytes'] or digest.hexdigest()!=item['sha256']:raise ValueError('Package payload SHA-256 mismatch')
                _atomic(stage/'manifest.json',manifest);_validate_payload(stage,manifest)
            side=_task_side(manifest['task']) or 'left'
            _atomic(stage/'module.json',dict(schema=REGISTRY_SCHEMA,id=manifest['id'],enabled=False,
                config=_configuration({'side':side}),manifest_sha256=_hash(stage/'manifest.json'),
                source_package_sha256=_hash(source),imported_at=time.time()))
            with self._mutation():
                if any(p.name.casefold()==manifest['id'].casefold() for p in self.root.iterdir()):raise ValueError('Module ID already exists; remove it explicitly before importing a replacement')
                stage.rename(self._directory(manifest['id']))
                return self._entry(manifest['id'])
        finally:
            discard_publish_stage(stage,stage.parent)

    def configure(self,module_id,config):
        with self._mutation():
            entry=self._entry(module_id);directory=self._directory(module_id)
            install=_read(directory/'module.json');install['config']=_configuration(config,entry['config'],entry['runner'],entry['manifest']['task'])
            _atomic(directory/'module.json',install);return self._entry(module_id)

    def set_enabled(self,module_id,enabled):
        if type(enabled)!=bool:raise ValueError('enabled must be a boolean')
        with self._mutation():
            # Enabling is only permission to load. resolve() verifies the full
            # model before execution; this short mutation keeps list responsive.
            self._entry(module_id);directory=self._directory(module_id)
            install=_read(directory/'module.json');install['enabled']=enabled
            _atomic(directory/'module.json',install);return self._entry(module_id)

    def resolve(self,module_id):
        with self._lock:
            entry=self._entry(module_id)
            if not entry['enabled']:raise ValueError('Module is disabled')
        # Hash outside the metadata lock. Concurrent removal fails closed; after
        # hashing, reject an enable/config/install change before returning.
        verified=self._entry(module_id,verify=True)
        with self._lock:
            if self._entry(module_id)!=entry or verified!=entry:raise ValueError('Module changed while resolving; retry')
        return verified

    def remove(self,module_id):
        with self._mutation():
            entry=self._entry(module_id);directory=self._directory(module_id);_safe_tree(directory)
            expected={item['path'] for item in entry['manifest']['files']}|{'manifest.json','module.json'}
            actual={p.relative_to(directory).as_posix() for p in directory.rglob('*') if p.is_file()}
            if actual!=expected:raise ValueError('Unowned files found in module; refusing to remove them')
            tombstone=self.root/('.removed-'+uuid.uuid4().hex)
            directory.rename(tombstone)
            shutil.rmtree(tombstone)
            return dict(id=module_id,removed=True)


def load_locomotion_actor(checkpoint,device='cpu'):
    """Safe deterministic actor; predictor.predict(obs) -> NumPy action vector.

    Metadata is predictor.contract; environment settings are .contract['task'].
    This small actor runs on CPU; auto resolves to CPU, explicit accelerators
    are rejected rather than silently pretending to use them.
    """
    if device not in ('cpu','auto'):raise ValueError('Portable locomotion actor currently supports cpu/auto only')
    import numpy as np
    from safetensors.numpy import load_file
    path=Path(checkpoint);contract=_read(path.with_name('policy.json'));_validate_contract(contract,'g1-locomotion')
    _safetensors_header(path);weights=load_file(str(path))
    shapes=_actor_shapes(contract['actions'])
    if set(weights)!=set(shapes) or any(weights[k].shape!=v or not np.isfinite(weights[k]).all() for k,v in shapes.items()) or not (weights['std']>0).all():
        raise ValueError('Invalid portable locomotion actor tensors')
    class Actor:
        def __init__(self):self.contract=contract;self.device='cpu'
        def predict(self,observation):
            value=np.asarray(observation,dtype=np.float32)
            if value.shape!=(395,) or not np.isfinite(value).all():raise ValueError('Expected 395 finite observations')
            value=np.clip((value-weights['mean'])/weights['std'],-5.,5.)
            for index in range(4):
                value=value@weights[f'w{index}'].T+weights[f'b{index}']
                if index<3:
                    negative=value<0;value[negative]=np.expm1(value[negative])
            if not np.isfinite(value).all():raise ValueError('Nonfinite locomotion prediction')
            return np.clip(value,-20.,20.)
    return Actor()
