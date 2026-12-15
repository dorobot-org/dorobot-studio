"""Data-only walk23 packages, isolated from the historical 25-joint format."""
from pathlib import Path
import os
import shutil
import tempfile
import uuid
import zipfile

import zealot_walk23_contract as contract
from native_ppo_profiles import for_config,binding


def validate_payload(directory, manifest):
    from task_packages import _hash, _schemas, _requirements
    contract=binding(manifest['runner']).core('contract')
    from environment_catalog import normalize_environment_contract
    model=directory/'model/policy.safetensors'
    value=contract.load_metadata(model)
    contract.validate_weights(model)
    if (_hash(directory/'model/policy.json')!=manifest['model']['contract_sha256']
            or contract.scene_digest(value['reference'])!=manifest['model']['scene_sha256']
            or manifest['model'].get('contract_schema')!=contract.CONTRACT
            or manifest['model'].get('reference')!=value['reference']):
        raise ValueError('Walk23 package/model/scene identities disagree')
    if value.get('optimizer_sha256') is not None or value.get('resume_modes')!=[] or value.get('inference_only') is not True:
        raise ValueError('Walk23 deployment is inference-only and cannot promise continuation')
    if value.get('training_archive') is not None or value.get('training_archive_manifest_sha256') is not None:
        raise ValueError('Deployment packages cannot refer to local continuation archives')
    if (normalize_environment_contract(manifest.get('environment_contract'))['id']!='flat'
            or normalize_environment_contract(manifest['model'].get('environment_contract'))['id']!='flat'):
        raise ValueError('Walk23 packages require the frozen flat-ground scene')
    inputs,outputs=_schemas(contract.RUNNER,value)
    if (manifest.get('input_schema')!=inputs or manifest.get('output_schema')!=outputs
            or manifest.get('requirements')!=_requirements(contract.RUNNER)):
        raise ValueError('Walk23 runner schemas or dependencies were changed')
    return value


def export_package(config,source):
    from task_packages import _atomic,_hash,_identifier,_text,_frozen_task,_schemas,_requirements,_manifest,SCHEMA
    from environment_catalog import normalize_environment_contract
    contract=for_config(config).core('contract')
    value=contract.load_metadata(source);contract.validate_weights(source)
    output=Path(config['output']).resolve();output.mkdir(parents=True,exist_ok=True)
    package=output/'task-package.zip'
    if package.exists():raise ValueError('Deployment package exists; choose a new output directory')
    module_id=_identifier(config['id']);title=_text(config['title'],'title',200)
    description=_text(config.get('description',title),'description',2000)
    task=_frozen_task(dict(id=config.get('task_id',module_id),title=title,instruction=description))
    environment=normalize_environment_contract(None)
    if (output/'cancel').exists():raise InterruptedError('Walk23 package export cancelled')
    with tempfile.TemporaryDirectory(prefix='.walk23-package-',dir=output) as temporary:
        stage=Path(temporary);model=stage/'model';model.mkdir()
        before=contract.sha256(source);shutil.copyfile(source,model/'policy.safetensors')
        if contract.sha256(source)!=before or contract.sha256(model/'policy.safetensors')!=before:
            raise ValueError('Walk23 model changed during package export')
        deployment=dict(value,optimizer_sha256=None,resume_modes=[],supports_resume=False,inference_only=True)
        for key in ('training_archive','training_archive_manifest_sha256'):deployment.pop(key,None)
        _atomic(model/'policy.json',deployment)
        inputs,outputs=_schemas(contract.RUNNER,deployment)
        manifest=dict(schema=SCHEMA,id=module_id,version=config.get('version','1.0.0'),
            title=title,description=description,capability='locomotion',runner=contract.RUNNER,
            task=task,checkpoint_relative='model/policy.safetensors',environment_contract=environment,
            model=dict(contract_schema=contract.CONTRACT,scene_sha256=contract.scene_digest(value['reference']),
                contract_relative='model/policy.json',contract_sha256=_hash(model/'policy.json'),
                reference=value['reference'],environment_contract=environment),
            input_schema=inputs,output_schema=outputs,requirements=_requirements(contract.RUNNER),files=[])
        for path in sorted(model.iterdir()):
            manifest['files'].append(dict(path=path.relative_to(stage).as_posix(),bytes=path.stat().st_size,sha256=_hash(path)))
        _manifest(manifest);validate_payload(stage,manifest);_atomic(stage/'manifest.json',manifest)
        pending=output/('.package-'+uuid.uuid4().hex+'.pending')
        try:
            with zipfile.ZipFile(pending,'w',compression=zipfile.ZIP_STORED) as archive:
                for name in ['manifest.json',*[f['path'] for f in manifest['files']]]:
                    if (output/'cancel').exists():raise InterruptedError('Walk23 package export cancelled')
                    archive.write(stage/name,name)
            # Same-volume publication is atomic and refuses an existing file on
            # Windows and POSIX, including a concurrent export to this output.
            os.link(pending,package)
        finally:pending.unlink(missing_ok=True)
    result=dict(schema=SCHEMA,id=module_id,version=manifest['version'],runner=contract.RUNNER,
        package=str(package),filename=package.name,bytes=package.stat().st_size,sha256=_hash(package),manifest=manifest)
    _atomic(output/'export.json',result);_atomic(output/'progress.json',dict(phase='completed',step=2,total=2))
    return result
