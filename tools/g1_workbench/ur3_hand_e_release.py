"""Canonical Hand-E assets and the finite, separately qualified manual recipe.

The immutable candidate model keeps its original hash/readiness declarations.
This release records which product capabilities were actually exercised later.
Catalogue reads use only the standard library and never create a device.
"""
from copy import deepcopy
from functools import lru_cache
import hashlib
import json
from pathlib import Path
import shutil
import uuid

from ur3_hand_e_model import ROOT,CACHE,PROFILE_ID,HandECandidateModel,canonical,sha,validate_prepared,safe_file

MODEL_SHA256='9bfd9965b82cf7ac8d12a6ff21dbac4a916c78dc7315265c6af66619b6cc422a'
ASSEMBLY_SHA256='6654a0400cf91d867af97fd83e861b7a01cf136d8b3cd2197c77314bb61eea94'
ENVIRONMENT_ID='dual-ur3-hande-fixed-bench-25mm-v1'
SOURCE=ROOT/'data/robot_profiles/dual-ur3-hand-e'
NOTICES={'UR-LICENSE','ROBOTIQ-LICENSE','ROBOTIQ-GRIPPERS-LICENSE'}
DECLARATIONS={'data/robot_profiles/dual-ur3/sources.json':'arm_declaration_sha256',
    'data/robot_profiles/dual-ur3-hand-e/sources.json':'hande_declaration_sha256',
    'data/robot_profiles/dual-ur3-hand-e/assembly.json':'design_sha256'}


def checked_assets(directory,*,project_root=ROOT):
    record,digest=validate_prepared(directory)
    if digest!=ASSEMBLY_SHA256 or sha(canonical(record['contract']))!=MODEL_SHA256:
        raise ValueError('Published Hand-E assets differ from the qualified model/assembly')
    if not NOTICES<=set(record['files']):raise ValueError('Missing Hand-E BSD redistribution notices')
    for name,key in DECLARATIONS.items():
        if sha(safe_file(project_root,name).read_bytes().replace(b'\r\n',b'\n'))!=record['source_identity'][key]:
            raise ValueError('Hand-E source declaration differs: '+name)
    return record


def qualification():
    value=json.loads((SOURCE/'manual-qualification.json').read_text(encoding='utf-8'))
    if (value.get('schema')!='dorobot.hand-e-manual-product-qualification.v1'
            or value.get('model_sha256')!=MODEL_SHA256 or value.get('assembly_sha256')!=ASSEMBLY_SHA256
            or value.get('capabilities')!=dict(runtime=True,cameras=True,manual_capture=True,
                training=False,automatic_teacher=False,learned_policy=False,hardware_fit=False)
            or value.get('product_cases')!=['C2-left-v3','C3-right-v3-bound']):
        raise ValueError('Unknown Hand-E manual product qualification')
    return value


def publish_assets(source,*,cache=CACHE):
    """Publish inherited immutable files, then atomically select their pointer."""
    from artifact_staging import publish_staging_directory
    cache=Path(cache).absolute();cache.mkdir(parents=True,exist_ok=True)
    source=Path(source).resolve(strict=True);record=checked_assets(source)
    release=qualification();destination=cache/ASSEMBLY_SHA256
    if destination.exists():checked_assets(destination)
    else:
        with publish_staging_directory(cache,prefix='.hand-e-publish-') as stage:
            for name in ['assembly.json',*record['files']]:
                target=stage/name;target.parent.mkdir(parents=True,exist_ok=True)
                shutil.copyfile(safe_file(source,name),target)
            checked_assets(stage);stage.rename(destination)
    pointer=dict(schema='dorobot.hand-e-product-pointer.v1',profile_id=PROFILE_ID,
        assembly_sha256=ASSEMBLY_SHA256,model_sha256=MODEL_SHA256,
        qualification_sha256=sha(canonical(release)))
    pending=cache/('.current-'+uuid.uuid4().hex+'.pending')
    try:
        pending.write_bytes(canonical(pointer)+b'\n');pending.replace(cache/'current.json')
    finally:
        if pending.exists():pending.unlink()
    return dict(directory=str(destination),pointer=pointer)


@lru_cache(maxsize=4)
def _checked_publication(cache,signature):
    directory=Path(cache)/ASSEMBLY_SHA256
    checked_assets(directory)
    return True


def published_directory():
    """Fail closed on missing/changed release metadata and asset inventory."""
    pointer=json.loads((CACHE/'current.json').read_text(encoding='utf-8'))
    expected=dict(schema='dorobot.hand-e-product-pointer.v1',profile_id=PROFILE_ID,
        assembly_sha256=ASSEMBLY_SHA256,model_sha256=MODEL_SHA256,
        qualification_sha256=sha(canonical(qualification())))
    if pointer!=expected:raise ValueError('Hand-E product pointer differs from the qualified release')
    directory=CACHE/ASSEMBLY_SHA256
    record=json.loads(safe_file(directory,'assembly.json').read_text(encoding='utf-8'))
    files=[directory/'assembly.json',*[safe_file(directory,name) for name in record['files']],
        *[ROOT/name for name in DECLARATIONS]]
    signature=tuple((str(path),path.stat().st_mtime_ns,path.stat().st_size) for path in files)
    _checked_publication(str(CACHE),signature)
    return directory


def default_operation(environment=None):
    from environment_catalog import load_environment,environment_contract
    operation=json.loads((SOURCE/'operation.json').read_text(encoding='utf-8'))
    if sha(canonical(operation))!=qualification()['operation_sha256']:
        raise ValueError('Published Hand-E operation changed after qualification')
    document=load_environment(ENVIRONMENT_ID) if environment is None else environment
    if document!=operation['environment'] or environment_contract(document)!=operation['environment_contract']:
        raise ValueError('Hand-E supports only its qualified blocks workbench layout')
    return deepcopy(operation)


def published_model(environment=None,operation=None):
    from ur3_hand_e_factory import model_for_operation
    selected=default_operation(environment)
    if operation is not None and operation!=selected:
        raise ValueError('Task Hand-E operation differs from the published recipe')
    return model_for_operation(selected,prepared_directory=published_directory(),environment=selected['environment'])


def require_task_operation(task,operation):
    """Normal execution never relabels historical operation-less tasks."""
    from robot_contracts import resolve_robot_contract,validate_hand_e_operation
    if task.get('operation_contract') is None:raise ValueError('This Hand-E task has no frozen operation; create a new manual task')
    checked=validate_hand_e_operation(task['operation_contract'],resolve_robot_contract(task))
    if checked!=operation:raise ValueError('Frozen Hand-E task operation differs from the selected scene')
    return checked
