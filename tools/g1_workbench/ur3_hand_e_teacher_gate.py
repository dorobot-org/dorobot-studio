"""Self-contained finite teacher evidence; validation is not a physics controller.

The pointer activates only a complete, content-addressed canonical cache bundle.
Runtime checks never resolve historical tmp paths found in the archived plan.
This v2 publication-only verifier preserves the original physical run identity.
"""
from functools import lru_cache
import ast
import hashlib
import json
import math
import os
from pathlib import Path
import sys
import uuid

from task_workflows import UR3_BLOCK_POSITIONS, UR3_BLOCK_TEACHER
from local_paths import io_path
from ur3_hand_e_model import ROOT, CACHE, canonical, safe_file
from ur3_hand_e_release import (MODEL_SHA256, ASSEMBLY_SHA256, ENVIRONMENT_ID,
                                default_operation, published_directory)

RECEIPT = CACHE/'teacher-qualification.json'
PACKAGES = CACHE/'teacher-qualifications'
LEGACY_RECEIPT = ROOT/'data/robot_profiles/dual-ur3-hand-e/teacher-qualification.json'
SCHEMA = 'dorobot.ur3-hand-e-block-teacher-evidence.v2'
FRESH_SCHEMA = 'dorobot.ur3-hand-e-block-teacher-evidence.v3'
POINTER_SCHEMA = 'dorobot.ur3-hand-e-block-teacher-pointer.v1'
CONTROL_SOURCES = tuple('tools/g1_workbench/'+name+'.py' for name in (
    'ur3_hand_e_grasp', 'ur3_hand_e_core', 'ur3_hand_e_adapter', 'ur3_hand_e_model',
    'ur3_hand_e_factory', 'ur3_hand_e_release', 'joint_trajectory', 'pose_ik', 'kinematics',
    'spatial', 'simulation', 'nexus_physics', 'native_simulation', 'native_collision_build',
    'physics_contract', 'environment_catalog', 'environment_runtime', 'task_workflows',
    'robot_contracts', 'data_quality'))
RUNTIME_SOURCE = 'tools/g1_workbench/runtime.py'
SENSOR_SOURCES = tuple('tools/g1_workbench/'+name+'.py' for name in (
    'scene_profiles','rendering','render_nexus','native_sensor','presentation_native','windows_graphics'))


def _sha(path):
    with io_path(path).open('rb') as stream:return hashlib.file_digest(stream,'sha256').hexdigest()


def _bytes_sha(data):return hashlib.sha256(data).hexdigest()


def _read(path):return json.loads(io_path(path).read_text(encoding='utf-8'))


def _check(condition,message):
    if not condition:raise ValueError(message)


def _finite(value):return type(value) in (int,float) and math.isfinite(value)


def _current_binding():
    directory=published_directory();operation=default_operation()
    _check(_sha(directory/'assembly.json')==ASSEMBLY_SHA256,'Published teacher assembly changed')
    return dict(model_sha256=MODEL_SHA256,assembly_sha256=ASSEMBLY_SHA256,
        operation_sha256=_bytes_sha(canonical(operation)),environment_contract=operation['environment_contract'],
        physics_contract=operation['physics_contract'])


def runtime_control_regions(path):
    """Bind physical methods/step expressions, allowing independent metadata maintenance."""
    tree=ast.parse(io_path(path).read_text(encoding='utf-8'))
    owner=next(node for node in tree.body if isinstance(node,ast.ClassDef) and node.name=='Runtime')
    methods={node.name:node for node in owner.body if isinstance(node,ast.FunctionDef)}
    digest=lambda node:_bytes_sha(ast.dump(node,include_attributes=False).encode('utf-8'))
    regions={name:digest(methods[name]) for name in ('create_scene','agent_step')}
    run=methods['run']
    steps=[node for node in ast.walk(run) if isinstance(node,ast.Call) and isinstance(node.func,ast.Attribute)
           and node.func.attr=='step' and ast.dump(node.func.value)==ast.dump(ast.parse('self.sim',mode='eval').body)]
    _check(len(steps)==1,'Runtime physical owner step region changed')
    regions['owner_step_call']=digest(steps[0])
    for name in ('rates','module_period'):
        assignments=[node for node in ast.walk(run) if isinstance(node,ast.Assign)
                     and any(isinstance(target,ast.Name) and target.id==name for target in node.targets)]
        _check(len(assignments)==1,'Runtime physical owner rate/period region changed')
        regions['owner_'+name]=digest(assignments[0])
    return regions


def _inventory(directory):
    """Inspect links before descending; never traverse a substituted junction."""
    directory=io_path(directory).resolve(strict=True);pending=[directory];files={}
    while pending:
        current=pending.pop()
        for child in current.iterdir():
            _check(not child.is_symlink() and not child.is_junction(),'Linked teacher evidence entry is unsupported')
            if child.is_dir():pending.append(child)
            else:
                _check(child.is_file(),'Unsupported teacher evidence entry')
                files[child.relative_to(directory).as_posix()]=child
    return files


def _case_valid(case,index):
    initial=case.get('actual_initial_position_m',[])
    assessment=case.get('terminal',{}).get('evaluation',{})
    quality=assessment.get('geometry_quality',{})
    lift=assessment.get('lift_evidence',{})
    _check(case.get('passed') is True and case.get('teacher_used') is True
        and case.get('learned_policy_used') is False and case.get('object_commands_during_episode')==0
        and case.get('episode_boundary_resets')==1 and case.get('position_index')==index
        and case.get('source_group')==f'ur3-hande-block-left-anchor-{index}'
        and len(initial)==3 and all(_finite(x) and abs(x-y)<=1e-7 for x,y in zip(initial,UR3_BLOCK_POSITIONS[index]))
        and _finite(case.get('sim_time')) and 0.<case['sim_time']<=15.
        and type(case.get('controls')) is int and 0<case['controls']<=750,
        'Teacher case initial pose, episode controls or independent source group differs')
    _check(assessment.get('protocol')=='dorobot.ur3-hand-e-block.endpoint-score.v1'
        and all(assessment.get(key) is True for key in ('done','success','lift_verified','released','body_stable'))
        and quality.get('schema')=='dorobot.ur3-hand-e-block.geometry.v1'
        and quality.get('quality_valid') is True and quality.get('violation_latched') is False
        and _finite(quality.get('max_observed_penetration_m')) and 0.<=quality['max_observed_penetration_m']<=.0020001
        and lift.get('high_endpoints')==30 and type(lift.get('bilateral_endpoints')) is int
        and 25<=lift['bilateral_endpoints']<=30 and _finite(lift.get('minimum_rise_m')) and lift['minimum_rise_m']>=.05,
        'Teacher case did not meet measured bilateral lift and endpoint geometry gates')
    _check(assessment.get('placement_endpoints')==25 and _finite(assessment.get('held_seconds')) and assessment['held_seconds']>=.5
        and _finite(assessment.get('placement_error_xy_m')) and 0.<=assessment['placement_error_xy_m']<=.010
        and _finite(assessment.get('support_gap_m')) and abs(assessment['support_gap_m'])<=.002
        and _finite(assessment.get('tcp_retreat_m')) and assessment['tcp_retreat_m']>.040
        and _finite(assessment.get('settle_displacement_m')) and 0.<=assessment['settle_displacement_m']<.001,
        'Teacher case did not meet released stable placement gates')


def verify_bundle(directory,*,binding=None):
    """Verify archived bytes and live control/assets; no current tmp reads."""
    directory=io_path(directory).resolve(strict=True);inventory=_inventory(directory)
    manifest=_read(safe_file(directory,'manifest.json'));files=manifest.get('files',{})
    _check(manifest.get('schema') in (SCHEMA,FRESH_SCHEMA) and manifest.get('platform')==sys.platform
        and manifest.get('teacher_id')==UR3_BLOCK_TEACHER and manifest.get('model_sha256')==MODEL_SHA256
        and manifest.get('assembly_sha256')==ASSEMBLY_SHA256 and manifest.get('environment_id')==ENVIRONMENT_ID
        and manifest.get('positions_m')==[list(p) for p in UR3_BLOCK_POSITIONS]
        and manifest.get('position_jitter_m')==0. and manifest.get('yaw_jitter_rad')==0.
        and manifest.get('continuous_domain_qualified') is False,'Teacher package identity or discrete recipe differs')
    _check(set(inventory)=={'manifest.json',*files},'Teacher package is incomplete or has unmanifested entries')
    for name,digest in files.items():
        _check(_sha(safe_file(directory,name))==digest,'Teacher package evidence changed: '+name)
    selected=_current_binding() if binding is None else binding
    _check(manifest.get('asset_binding')==selected,'Teacher qualification differs from actual published model/scene/operation/physics')
    controls=manifest.get('control_sources',{})
    _check(set(controls)==set(CONTROL_SOURCES),'Teacher package omits or expands its production control bindings')
    history=manifest.get('history',{})
    plan=_read(safe_file(directory,history['frozen_plan_file']))
    sources=plan['source_files'];task=plan['frozen_task']
    _check(task['robot_contract']['model_sha256']==MODEL_SHA256
        and _bytes_sha(canonical(task['operation_contract']))==selected['operation_sha256']
        and task['environment_contract']==selected['environment_contract']
        and task['physics_contract']==selected['physics_contract']
        and plan['positions_m']==manifest['positions_m'],'Archived physical plan differs from the selected actual contract')
    for name,digest in controls.items():
        _check(sources.get(name)==digest,'Teacher controller identity was relabelled after the physical matrix')
        _check(_sha(safe_file(ROOT,name))==digest,'Teacher production control changed: '+name)
    runtime=manifest.get('runtime_control',{})
    _check(runtime.get('source_file')==RUNTIME_SOURCE
        and files.get(runtime.get('snapshot_file'))==sources.get(RUNTIME_SOURCE),
        'Runtime controller snapshot differs from the original physical plan')
    archived_regions=runtime_control_regions(safe_file(directory,runtime['snapshot_file']))
    _check(runtime.get('regions')==archived_regions==runtime_control_regions(safe_file(ROOT,RUNTIME_SOURCE)),
           'Runtime physical control changed; metadata-only amendments are allowed')
    physics=manifest.get('physics_build_files',{})
    _check(len(physics)==2 and all(name.startswith('.cache/native-simulation/') and not name.endswith('.log') for name in physics),
           'Teacher package needs its two canonical physics build identities')
    for name,digest in physics.items():
        _check(sources.get(name)==digest,'Teacher physics build was relabelled after qualification')
        _check(_sha(safe_file(ROOT,name))==digest,'Teacher canonical physics build changed')
    runner=history['runner_source_file'];snapshot=history['runner_snapshot_file']
    _check(files.get(snapshot)==sources.get(runner),'Archived executed runner does not match the frozen physical source')
    if manifest['schema']==SCHEMA:
        publication=manifest.get('publication',{})
        amendment=_read(safe_file(directory,publication['amendment_file']))
        _check(amendment.get('schema')=='dorobot.ur3-teacher-self-contained-publication-amendment.v1'
            and amendment.get('original_script_sha256')==files[snapshot]
            and amendment.get('executed_plan_sha256')==files[history['frozen_plan_file']]
            and amendment.get('amended_script_sha256')==files[publication['runner_snapshot_file']]
            and amendment.get('amended_gate_sha256')==files[publication['gate_snapshot_file']],
            'Publication-only amendment does not preserve the executed physical identities')
    else:
        from scene_profiles import observation_contract
        _check(task.get('observation_profile')==observation_contract('nexus-balanced-rgbd-v3')
            and manifest.get('observation_profile')==task['observation_profile'],
            'Fresh teacher qualification requires the exact corrected RGB-D v3 contract')
        snapshots=history.get('source_snapshots',{})
        _check(set(snapshots)==set(sources),'Fresh teacher package must archive every frozen source')
        for name,path in snapshots.items():
            _check(files.get(path)==sources[name],'Fresh source archive differs from executed plan: '+name)
        sensors=manifest.get('sensor_sources',{})
        _check(set(sensors)==set(SENSOR_SOURCES),'Fresh teacher package must bind its actual rendering sources')
        for name,digest in sensors.items():
            _check(sources.get(name)==digest and _sha(safe_file(ROOT,name))==digest,
                   'Fresh teacher sensor rendering source changed: '+name)
        summary=_read(safe_file(directory,history['matrix_result_file']))
        _check(summary.get('passed') is True and len(summary.get('cases',[]))==5
            and all(row.get('passed') is True for row in summary['cases']), 'Fresh physical matrix did not pass all cases')
    cases=manifest.get('cases',[])
    _check(len(cases)==5 and {row.get('position_index') for row in cases}==set(range(5)),
           'Automatic teaching requires all five independent physical start cases')
    for case in cases:
        _case_valid(_read(safe_file(directory,case['result_file'])),case['position_index'])
        supervisor=_read(safe_file(directory,case['supervisor_file']))
        _check(supervisor.get('exit_code')==0 and supervisor.get('timed_out') is False
            and supervisor.get('owned_processes_alive')==[] and supervisor.get('cleanup_errors')==[],
            'A teacher physical case did not finish and clean up its owned processes')
        if manifest['schema']==FRESH_SCHEMA:
            prefix=f'cases/{case["position_index"]}/'
            for label in ('home','hold','released'):
                state=_read(safe_file(directory,prefix+label+'-state.json'))
                _check(state.get('observation_profile')==task['observation_profile'],
                       'Fresh teacher camera capture changed its frozen sensor recipe')
                for camera in ('head','left_wrist','right_wrist'):
                    for suffix in ('-rgb.png','-depth.npy'):
                        _check(prefix+label+'-'+camera+suffix in files,'Fresh teacher camera evidence is incomplete')
    return manifest


def _atomic_write_bytes(path,data,*,expected_previous_pointer_sha256=None):
    """Complete inherited same-directory file, then atomic no-overwrite activation."""
    path=Path(path).absolute();parent=path.parent.resolve(strict=True)
    _check(path.parent==parent,'Teacher pointer parent must be an existing resolved directory')
    for node in (parent,*parent.parents):
        _check(not node.is_symlink() and not node.is_junction(),'Teacher pointer parent cannot traverse linked components')
    pending=parent/('.'+path.name+'.'+uuid.uuid4().hex+'.pending')
    try:
        with pending.open('xb') as stream:
            stream.write(data);stream.flush();os.fsync(stream.fileno())
        _check(parent.resolve(strict=True)==parent,'Teacher pointer parent changed during staging')
        if expected_previous_pointer_sha256 is not None:
            _check(not path.is_symlink() and not path.is_junction(),'Teacher pointer cannot be linked')
            _check(_sha(path)==expected_previous_pointer_sha256,'Stale expected teacher pointer; publication rejected')
            os.replace(pending,path)
        elif os.name=='nt':os.rename(pending,path)  # Windows refuses an existing destination.
        else:
            os.link(pending,path);pending.unlink()
            descriptor=os.open(parent,os.O_RDONLY|os.O_DIRECTORY)
            try:os.fsync(descriptor)
            finally:os.close(descriptor)
    finally:
        if pending.exists():
            _check(parent.resolve(strict=True)==parent and not pending.is_symlink() and not pending.is_junction()
                   and pending.resolve(strict=True).parent==parent,'Teacher staging cleanup escaped its parent')
            pending.unlink()


def atomic_create_json(path,value):
    _atomic_write_bytes(path,canonical(value)+b'\n')


def publish_bundle(manifest,payloads,*,expected_previous_pointer_sha256=None):
    """Serialize publishers, preserving old bytes before an explicit CAS update."""
    cache=Path(CACHE).absolute()
    _check(cache.resolve(strict=True)==cache,'Teacher cache must be an existing resolved directory')
    for node in (cache,*cache.parents):
        _check(not node.is_symlink() and not node.is_junction(),'Teacher cache cannot traverse linked components')
    lock=cache/'.teacher-publication.lock';token=uuid.uuid4().hex.encode()
    with lock.open('xb') as stream:
        stream.write(token);stream.flush();os.fsync(stream.fileno())
    try:
        return _publish_bundle(manifest,payloads,expected_previous_pointer_sha256=expected_previous_pointer_sha256)
    finally:
        _check(cache.resolve(strict=True)==cache and not lock.is_symlink() and not lock.is_junction()
               and lock.read_bytes()==token,'Teacher publication lock ownership changed')
        lock.unlink()


def _publish_bundle(manifest,payloads,*,expected_previous_pointer_sha256=None):
    """Explicit CPU publication entry; runtime qualification() is read-only."""
    from artifact_staging import publish_staging_directory
    if LEGACY_RECEIPT.exists():raise FileExistsError('Legacy teacher qualification exists; explicit migration is required')
    previous=None
    if expected_previous_pointer_sha256 is None:
        if RECEIPT.exists():raise FileExistsError('Teacher qualification already exists; publication never overwrites it')
    else:
        _check(isinstance(expected_previous_pointer_sha256,str) and len(expected_previous_pointer_sha256)==64
            and all(c in '0123456789abcdef' for c in expected_previous_pointer_sha256),'Expected pointer SHA256 must be lowercase hexadecimal')
        _check(RECEIPT.exists() and not RECEIPT.is_symlink() and not RECEIPT.is_junction(),'CAS requires an existing ordinary teacher pointer')
        previous=RECEIPT.read_bytes()
        _check(_bytes_sha(previous)==expected_previous_pointer_sha256,'Stale expected teacher pointer; publication rejected')
    _check(manifest['files']=={name:_bytes_sha(data) for name,data in payloads.items()},'Teacher payload bytes differ from manifest')
    cache=Path(CACHE).resolve(strict=True);packages=Path(PACKAGES).absolute()
    _check(packages.parent==cache,'Teacher packages must stay in their canonical cache')
    packages.mkdir(exist_ok=True)
    _check(packages.resolve(strict=True)==packages and not packages.is_symlink() and not packages.is_junction(),
           'Teacher package directory cannot be linked outside the canonical cache')
    data=canonical(manifest)+b'\n';identity=_bytes_sha(data);destination=packages/identity
    with publish_staging_directory(io_path(packages),prefix='.teacher-qualification-stage-') as stage:
        for name,contents in {**payloads,'manifest.json':data}.items():
            relative=Path(name)
            _check(not relative.is_absolute() and '..' not in relative.parts and '\\' not in name and ':' not in name,
                   'Teacher package payload escapes its stage')
            target=io_path(stage/relative);target.parent.mkdir(parents=True,exist_ok=True)
            with target.open('xb') as stream:stream.write(contents);stream.flush();os.fsync(stream.fileno())
        verify_bundle(stage)
        if destination.exists():verify_bundle(destination);_check(_sha(destination/'manifest.json')==identity,'Existing teacher package has wrong content identity')
        else:stage.rename(destination)
    pointer=dict(schema=POINTER_SCHEMA,package_sha256=identity,teacher_id=UR3_BLOCK_TEACHER,
                 model_sha256=MODEL_SHA256,assembly_sha256=ASSEMBLY_SHA256)
    if previous is None:atomic_create_json(RECEIPT,pointer)
    else:
        old=json.loads(previous)
        old_identity=old.get('package_sha256','')
        _check(old.get('schema')==POINTER_SCHEMA and len(old_identity)==64
            and all(c in '0123456789abcdef' for c in old_identity),'Previous teacher pointer is invalid')
        old_directory=safe_file(packages,old_identity)
        _check(old_directory.is_dir() and _sha(safe_file(old_directory,'manifest.json'))==old_identity,
               'Previous teacher bundle must remain intact before replacement')
        history=cache/'teacher-pointer-history';history.mkdir(exist_ok=True)
        _check(history.resolve(strict=True)==history and not history.is_symlink() and not history.is_junction(),
               'Teacher pointer history cannot be linked')
        archive=history/(expected_previous_pointer_sha256+'.json')
        if archive.exists():
            _check(not archive.is_symlink() and not archive.is_junction() and archive.read_bytes()==previous,'Archived pointer bytes differ or path is linked')
        else:_atomic_write_bytes(archive,previous)
        _atomic_write_bytes(RECEIPT,canonical(pointer)+b'\n',expected_previous_pointer_sha256=expected_previous_pointer_sha256)
    return dict(pointer=pointer,directory=str(destination))


@lru_cache(maxsize=4)
def _verified(signature,directory,binding_text):
    verify_bundle(directory,binding=json.loads(binding_text));return True


def qualification():
    pointer=_read(RECEIPT);identity=pointer.get('package_sha256','')
    _check(pointer.get('schema')==POINTER_SCHEMA and pointer.get('teacher_id')==UR3_BLOCK_TEACHER
        and pointer.get('model_sha256')==MODEL_SHA256 and pointer.get('assembly_sha256')==ASSEMBLY_SHA256
        and len(identity)==64 and all(c in '0123456789abcdef' for c in identity),'Unknown teacher qualification pointer')
    directory=Path(PACKAGES)/identity
    _check(directory.resolve(strict=True)==directory.absolute() and not directory.is_symlink() and not directory.is_junction(),
           'Teacher package pointer cannot follow a linked directory')
    _check(_sha(safe_file(directory,'manifest.json'))==identity,'Teacher package manifest content identity changed')
    manifest=_read(directory/'manifest.json');inventory=_inventory(directory)
    files=[RECEIPT,*inventory.values(),safe_file(ROOT,RUNTIME_SOURCE),*[safe_file(ROOT,name) for name in manifest['control_sources']],
           *[safe_file(ROOT,name) for name in manifest['physics_build_files']],
           *[safe_file(ROOT,name) for name in manifest.get('sensor_sources',{})]]
    signature=tuple((str(path),path.stat().st_mtime_ns,path.stat().st_size) for path in files)
    binding=_current_binding()
    _verified(signature,str(directory),json.dumps(binding,sort_keys=True))
    return manifest


def status():
    try:
        value=qualification()
        return dict(qualified=True,teacher_id=UR3_BLOCK_TEACHER,positions_tested=5,positions_m=value['positions_m'],
                    continuous_domain_qualified=False,evidence=RECEIPT.relative_to(ROOT).as_posix(),reason='')
    except (OSError,ValueError,KeyError,TypeError,SyntaxError,StopIteration) as error:
        return dict(qualified=False,teacher_id=UR3_BLOCK_TEACHER,positions_tested=0,
                    continuous_domain_qualified=False,reason=str(error))


def require_qualified():
    selected=status()
    if not selected['qualified']:
        raise ValueError('Hand-E automatic teacher awaits the five-anchor physical qualification: '+selected['reason'])
    return selected
