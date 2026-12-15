"""Portable morphology identities shared by task, data and policy adapters.

Missing historical metadata denotes only the original 29-axis reference. An
action vector's length never selects a robot. No function creates a GPU device.
"""
from copy import deepcopy
from functools import lru_cache
import hashlib
import json
from pathlib import Path
import re

from robot_profiles import G1_ID, G1_23_ID, UR3_HAND_E_ID, profile_definition as get_profile

LEGACY_REFERENCE_DIGEST='ad2471748c26a38c4910ae9340f663bb29d8b60b78d4610fc523b785fcdee7ff'


def profile_id(value):
    if not isinstance(value, dict):
        raise ValueError('Robot identity must be an object')
    contract = value.get('robot_contract')
    declared = value.get('robot_profile_id')
    legacy_declared=value.get('robot_profile')
    if declared is not None and legacy_declared is not None and declared!=legacy_declared:
        raise ValueError('Runtime robot profile fields disagree')
    if declared is None:declared=legacy_declared
    if contract is not None:
        if not isinstance(contract, dict):
            raise ValueError('Invalid frozen robot contract')
        selected = contract.get('profile_id')
        if declared is not None and selected != declared:
            raise ValueError('Robot profile differs from its frozen contract')
        declared = selected
    result = G1_ID if declared is None else declared
    get_profile(result)
    return result


@lru_cache(maxsize=1)
def legacy_model_identity():
    # Offline data bundles need joint limits and model identity, not visual
    # meshes. The portable declaration is accepted only at the known reference
    # hash; a self-consistent arbitrary 16-value model cannot impersonate it.
    portable=Path(__file__).resolve().parents[2]/'data/g1_workbench/robot-reference-contract.json'
    if portable.is_file():
        native=json.loads(portable.read_text(encoding='utf-8'))
        digest=hashlib.sha256(json.dumps(native,sort_keys=True,separators=(',',':')).encode()).hexdigest()
        if digest!=LEGACY_REFERENCE_DIGEST:raise ValueError('Portable reference contract differs from the original 29-axis assembly')
        return native,digest
    from nexus_model import model_contract
    native,digest=model_contract('fixed')
    if digest!=LEGACY_REFERENCE_DIGEST:
        raise ValueError('Prepared reference assets differ from the original 29-axis model; declare a new version explicitly')
    return native,digest


def model_for_profile(selected, *, require_ready=True,environment=None,operation_contract=None):
    from robot_profiles import require_runnable_profile
    if require_ready:
        require_runnable_profile(selected)
    else:
        get_profile(selected)
    if selected == G1_ID:
        return None
    if selected == G1_23_ID:
        from g1_23_model import custom_model
        return custom_model()
    if selected == UR3_HAND_E_ID:
        from ur3_hand_e_release import published_model
        return published_model(environment,operation_contract)
    raise ValueError('This robot configuration has no qualified manipulation runtime adapter')


def freeze_robot_contract(model=None):
    selected = getattr(model, 'profile', G1_ID)
    profile = get_profile(selected)
    native, digest = ((model.contract, model.digest) if model is not None else legacy_model_identity())
    result = dict(schema='dorobot.manipulation-robot.v1', profile_id=selected,
        model_sha256=digest, action_names=profile['action_names'],
        action_units=profile['action_units'], state_dimension=profile['state_dimension'],
        camera_channels=profile['camera_channels'], model_contract=deepcopy(native))
    if model is not None:
        result['sensor_sampling_contract'] = deepcopy(model.sensor_sampling)
    if selected==UR3_HAND_E_ID:_validate_hand_e(result)
    return result


def simulation_contract(sim):
    result = freeze_robot_contract(getattr(sim, 'robot_model', None))
    if result['model_sha256'] != sim.digest:
        raise ValueError('Runtime model differs from its robot profile')
    return result


def resolve_robot_contract(value, *, verify_model=False, prepared_model=None):
    selected = profile_id(value)
    declared = value.get('robot_contract')
    names = get_profile(selected)['action_names']
    if 'action_names' in value:
        if value['action_names']!=names:raise ValueError('Robot action layout contract mismatch')
    if declared is not None:
        if (declared.get('schema') != 'dorobot.manipulation-robot.v1'
                or not isinstance(declared.get('model_sha256'),str)
                or not re.fullmatch('[0-9a-f]{64}',declared['model_sha256'])
                or declared.get('action_names') != names
                or declared.get('action_units') != get_profile(selected)['action_units']
                or declared.get('state_dimension') != len(names)
                or declared.get('camera_channels') != get_profile(selected)['camera_channels']):
            raise ValueError('Frozen robot action/state/camera contract mismatch')
        if value.get('model_sha256', declared.get('model_sha256')) != declared.get('model_sha256'):
            raise ValueError('Model hash differs from the frozen robot contract')
        if selected==UR3_HAND_E_ID:_validate_hand_e(declared)
        if verify_model:
            expected = freeze_robot_contract(data_model(value,prepared_model=prepared_model))
            if declared != expected:
                raise ValueError('Frozen robot model or sensor sampling differs from the prepared assets')
        return deepcopy(declared)
    if selected != G1_ID:
        raise ValueError('This morphology requires an explicit frozen robot contract')
    # An old task may have no model hash until its first recording. An old
    # frame/checkpoint does have one, which must establish the reference body.
    expected = freeze_robot_contract()
    if verify_model and value.get('model_sha256', expected['model_sha256']) != expected['model_sha256']:
        raise ValueError('Unprofiled historical model is not the original 29-axis reference')
    return expected


def require_robot_match(left, right, *, verify_model=False, prepared_model=None):
    a = resolve_robot_contract(left, verify_model=verify_model,prepared_model=prepared_model)
    b = resolve_robot_contract(right, verify_model=verify_model,prepared_model=prepared_model)
    if a != b:
        raise ValueError('Robot/model/action/camera contract differs; select its frozen robot configuration')
    return a


def action_names(value):
    return list(resolve_robot_contract(value)['action_names'])


def camera_shapes(value):
    contract = resolve_robot_contract(value)
    cameras = camera_calibration(value)
    if cameras is None:
        return {name: (480, 640) for name in contract['camera_channels']}
    return {name: (int(cameras[name]['height']), int(cameras[name]['width']))
            for name in contract['camera_channels']}


def _validate_hand_e(robot):
    """Recognize the independently pinned candidate, never a generic 14-vector."""
    from ur3_hand_e_adapter import MODEL_SHA256
    from ur3_hand_e_model import ACTION_NAMES,PHYSICAL_NAMES,canonical,sha
    native=robot.get('model_contract')
    if (robot.get('model_sha256')!=MODEL_SHA256 or not isinstance(native,dict)
            or sha(canonical(native))!=MODEL_SHA256 or native.get('profile_id')!=UR3_HAND_E_ID
            or native.get('action_names')!=list(ACTION_NAMES) or native.get('action_units')!=['rad']*12+['m']*2
            or native.get('physical_state_names')!=list(PHYSICAL_NAMES) or native.get('physical_state_dimension')!=16
            or robot.get('sensor_sampling_contract')!=native.get('sensor_sampling')):
        raise ValueError('Hand-E requires its exact 9bfd model/action/physical-state/camera contract')
    return native


def data_model(value, *, prepared_model=None):
    """Offline asset lookup only; does not register a manipulation factory."""
    selected=profile_id(value)
    if prepared_model is not None:
        if selected!=UR3_HAND_E_ID or getattr(prepared_model,'profile',None)!=selected:
            raise ValueError('Explicit prepared data models are supported only for the known Hand-E profile')
        _validate_hand_e(freeze_robot_contract(prepared_model))
        _verify_hand_e_model(prepared_model)
        return prepared_model
    if selected==UR3_HAND_E_ID:
        from ur3_hand_e_model import HandECandidateModel
        model=HandECandidateModel()
        _validate_hand_e(freeze_robot_contract(model))
        _verify_hand_e_model(model)
        return model
    return model_for_profile(selected,require_ready=False)


def _verify_hand_e_model(model):
    from ur3_hand_e_model import validate_prepared
    from ur3_hand_e_adapter import ASSEMBLY_SHA256
    record,digest=validate_prepared(model.asset_root)
    if (digest!=ASSEMBLY_SHA256 or model.assembly_sha256!=ASSEMBLY_SHA256
            or record['contract']!=model.contract):
        raise ValueError('Prepared Hand-E assembly payload differs from the pinned 9bfd model')


def camera_calibration(value):
    robot=resolve_robot_contract(value)
    if robot['profile_id']==UR3_HAND_E_ID:return deepcopy(_validate_hand_e(robot)['sensor_sampling'])
    return deepcopy(robot['model_contract'].get('cameras'))


def data_physics(value):
    """Hand-E data must name the selected numerical variant explicitly."""
    from physics_contract import normalize_physics_contract,require_physics_contract,physics_contract,CONTACT_VARIANT
    if profile_id(value)==UR3_HAND_E_ID:
        if value.get('physics_contract') is None:raise ValueError('Hand-E data requires an explicit contact physics contract')
        return require_physics_contract(value['physics_contract'],physics_contract('fixed',variant=CONTACT_VARIANT))
    return normalize_physics_contract(value.get('physics_contract'))


def hand_e_bundle_payload(value, *, prepared_model=None, project_root=None):
    """Only verified manifest assets, declarations and BSD notices are portable."""
    from ur3_hand_e_model import ROOT,validate_prepared,safe_file,canonical,sha
    from ur3_hand_e_adapter import ASSEMBLY_SHA256
    robot=resolve_robot_contract(value)
    if robot['profile_id']!=UR3_HAND_E_ID:raise ValueError('This asset payload is exclusively Hand-E')
    model=data_model(value,prepared_model=prepared_model)
    record,digest=validate_prepared(model.asset_root)
    if digest!=ASSEMBLY_SHA256 or record['contract']!=robot['model_contract']:raise ValueError('Prepared Hand-E payload differs from its frozen model')
    import os
    actual=set()
    for parent,directories,files in os.walk(model.asset_root,followlinks=False):
        for name in [*directories,*files]:
            path=Path(parent)/name
            if path.is_symlink() or path.is_junction():raise ValueError('Hand-E payload cannot include linked paths')
        actual.update((Path(parent)/name).relative_to(model.asset_root).as_posix() for name in files)
    if actual!=set(record['files'])|{'assembly.json'}:raise ValueError('Hand-E payload contains unknown or missing files')
    base=Path('.cache/robot-profiles/dual-ur3-hand-e');directory=base/ASSEMBLY_SHA256
    payload={}
    for name in ['assembly.json',*sorted(record['files'])]:
        payload[(directory/name).as_posix()]=safe_file(model.asset_root,name).read_bytes()
    required_notices={'UR-LICENSE','ROBOTIQ-LICENSE','ROBOTIQ-GRIPPERS-LICENSE'}
    if not required_notices<=set(record['files']):raise ValueError('Hand-E payload is missing its redistribution notices')
    source_root=Path(project_root) if project_root is not None else ROOT
    declarations={
        'data/robot_profiles/dual-ur3/sources.json':'arm_declaration_sha256',
        'data/robot_profiles/dual-ur3-hand-e/sources.json':'hande_declaration_sha256',
        'data/robot_profiles/dual-ur3-hand-e/assembly.json':'design_sha256'}
    for name,key in declarations.items():
        raw=safe_file(source_root,name).read_bytes()
        if sha(raw.replace(b'\r\n',b'\n'))!=record['source_identity'][key]:raise ValueError('Hand-E source declaration differs: '+name)
        payload[name]=raw
    payload[(base/'current.json').as_posix()]=canonical(dict(assembly_sha256=ASSEMBLY_SHA256))+b'\n'
    manifest=dict(schema='dorobot.hand-e-offline-assets.v1',profile_id=UR3_HAND_E_ID,
        model_sha256=robot['model_sha256'],assembly_sha256=ASSEMBLY_SHA256,directory=directory.as_posix(),
        files={name:dict(bytes=len(raw),sha256=sha(raw)) for name,raw in sorted(payload.items())})
    return manifest,payload


def verify_hand_e_bundle_assets(root,value):
    from ur3_hand_e_model import HandECandidateModel,safe_file
    from ur3_hand_e_adapter import ASSEMBLY_SHA256
    root=Path(root).resolve(strict=True)
    manifest=value.get('robot_asset_manifest')
    expected_directory='.cache/robot-profiles/dual-ur3-hand-e/'+ASSEMBLY_SHA256
    if not isinstance(manifest,dict) or manifest.get('directory')!=expected_directory:
        raise ValueError('Hand-E offline bundle requires its explicit verified asset manifest')
    safe_file(root,expected_directory+'/assembly.json')
    model=HandECandidateModel(root/expected_directory)
    expected,payload=hand_e_bundle_payload(value,prepared_model=model,project_root=root)
    if manifest!=expected:raise ValueError('Hand-E offline asset manifest differs from the frozen payload')
    for name,raw in payload.items():
        if safe_file(root,name).read_bytes()!=raw:raise ValueError('Hand-E bundle payload differs: '+name)
    return model


def is_hand_e(value):
    return profile_id(value)==UR3_HAND_E_ID


def validate_hand_e_operation(value,robot):
    """Portable user-selected operation; contains no prepared/local paths."""
    import math
    from environment_catalog import validate_environment_document,environment_contract
    from ur3_hand_e_adapter import ASSEMBLY_SHA256,ENVIRONMENT_ROLES
    _validate_hand_e(robot)
    keys={'schema','robot_profile_id','model_sha256','assembly_sha256','environment','environment_contract','physics_contract','home_action','action_rates','environment_roles'}
    if (not isinstance(value,dict) or set(value)!=keys or value['schema']!='dorobot.hand-e-operation.v1'
            or value['robot_profile_id']!=UR3_HAND_E_ID or value['model_sha256']!=robot['model_sha256']
            or value['assembly_sha256']!=ASSEMBLY_SHA256):raise ValueError('Select an explicit known Hand-E operation context')
    data_physics(dict(robot_contract=robot,physics_contract=value['physics_contract']))
    document=validate_environment_document(deepcopy(value['environment']))
    if environment_contract(document)!=value['environment_contract']:raise ValueError('Hand-E operation environment document/contract differs')
    bounds=[c['bounds'] for c in robot['model_contract']['controller']['coordinates'][:12]]+[[0.,.05],[0.,.05]]
    for field in ('home_action','action_rates'):
        values=value[field]
        if (not isinstance(values,(list,tuple)) or len(values)!=14
                or any(type(v) not in (int,float) or not math.isfinite(v) for v in values)):
            raise ValueError('Hand-E operation requires fourteen finite SI '+field)
        if field=='home_action' and any(not lo<=v<=hi for v,(lo,hi) in zip(values,bounds,strict=True)):
            raise ValueError('Hand-E operation Home exceeds the frozen action bounds')
        if field=='action_rates' and any(v<=0 for v in values):raise ValueError('Hand-E operation rates must be positive')
    roles=value['environment_roles'];physical={o['id']:o for o in document['objects'] if o['colliders']}
    if not isinstance(roles,dict) or set(roles)!=set(physical):raise ValueError('Hand-E operation roles must cover every physical object')
    if any(role not in ENVIRONMENT_ROLES or (role!='environment' and physical[name]['motion']!='fixed') for name,role in roles.items()):
        raise ValueError('Invalid Hand-E operation environment role')
    return deepcopy(value)


def hand_e_selected_scene(sim):
    """Freeze metadata from an explicitly selected live model, never a factory."""
    from environment_catalog import environment_contract
    from ur3_hand_e_adapter import ASSEMBLY_SHA256
    robot=simulation_contract(sim)
    if robot['profile_id']!=UR3_HAND_E_ID:raise ValueError('Select a configured Hand-E scene before loading this model')
    model=sim.robot_model
    try:
        operation=dict(schema='dorobot.hand-e-operation.v1',robot_profile_id=UR3_HAND_E_ID,model_sha256=robot['model_sha256'],
            assembly_sha256=ASSEMBLY_SHA256,environment=deepcopy(sim.environment),environment_contract=environment_contract(sim.environment),
            physics_contract=deepcopy(model.physics_contract),home_action=list(model.home_action),action_rates=list(model.action_rates),environment_roles=dict(model.environment_roles))
    except AttributeError:raise ValueError('The selected Hand-E scene has no explicit operation context') from None
    operation=validate_hand_e_operation(operation,robot)
    state=sim.state()
    scene={key:deepcopy(state.get(key)) for key in ('robot_contract','physics_contract','environment_contract','observation_profile','camera_calibration','sensor_sampling_contract')}
    scene['operation_contract']=operation
    require_hand_e_scene(dict(robot_contract=robot,physics_contract=operation['physics_contract'],environment_contract=operation['environment_contract'],
        observation_profile=scene['observation_profile']),scene)
    return scene


def require_hand_e_scene(model,scene):
    from environment_catalog import normalize_environment_contract
    from scene_profiles import is_rgbd_sensor_profile
    robot=require_robot_match(model,scene)
    if robot['profile_id']!=UR3_HAND_E_ID:raise ValueError('Expected an explicit Hand-E scene contract')
    data_physics(model);data_physics(scene)
    if normalize_environment_contract(model.get('environment_contract'))!=normalize_environment_contract(scene.get('environment_contract')):
        raise ValueError('Hand-E model and selected scene environments differ')
    if (not isinstance(model.get('observation_profile'),dict)
            or not is_rgbd_sensor_profile(model['observation_profile'])
            or scene.get('observation_profile')!=model['observation_profile']):
        raise ValueError('Hand-E inference requires matching registered RGB-D observation contracts')
    if (scene.get('sensor_sampling_contract')!=robot['sensor_sampling_contract']
            or scene.get('camera_calibration')!=camera_calibration(model)):
        raise ValueError('Hand-E selected scene camera calibration/sampling differs')
    operation=validate_hand_e_operation(scene.get('operation_contract'),robot)
    if operation['environment_contract']!=scene['environment_contract']:raise ValueError('Hand-E scene and operation environments differ')
    if model.get('operation_contract') is not None and validate_hand_e_operation(model['operation_contract'],robot)!=operation:
        raise ValueError('Hand-E selected operation differs from the model operation')
    return robot
